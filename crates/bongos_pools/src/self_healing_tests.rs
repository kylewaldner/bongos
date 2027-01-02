//! The fix-queue sink and the heal budget over real queues: locally in a state store, and on a
//! remote authority kept in memory. The clock is the queues' injected one; nothing sleeps, and each test has its own
//! store.

use std::collections::BTreeMap;
use std::sync::Arc;

use bongos_hosted_model::SelfHealing;
use bongos_hosted_model::healing::{
    Filed, HealBegin, HealBudget, HealClaim, HealthStop, StopFacts, StopSink, StopSource,
};
use bongos_pools_model::{
    ClaimBy, Item, ItemState, LinkKind, QUEUES_NAMESPACE, TaskBranch, seq_key,
};
use bongos_project_repo::StateWriter;
use bongos_project_repo_model::authority::RetryPolicy;
use gpui::TestAppContext;

use crate::queue_links_tests::{bench, source};
use crate::queues::{Queues, QueuesParts, RemoteQueues};
use crate::queues_tests::{NOW, book, clock, items};
use crate::remote_queues::{QueueRecord, RemoteQueueStore, queue_key};
use crate::remote_test_support::{Clock, FakeRemote, InstantWaiter, engine};
use crate::self_healing::{
    DEDUPE_REQUIRED, LOCAL_ENGINE, PoolsHealBudget, PoolsStopSink, QueuesSource, heal_budget_for,
    stop_sink_for,
};

/// A fix queue de-duplicating on `signature`, with the fields a stop is filed with.
pub(crate) const FIXES: &str = "schema = 1\n[[queue]]\nname = \"fixes\"\nitem = { run = { type = \"text\", optional = true }, workflow = { type = \"text\", optional = true }, task = { type = \"text\", optional = true }, reason = { type = \"text\" }, class = { type = \"text\" }, signature = { type = \"text\" }, evidence = { type = \"text\", optional = true }, run_name = { type = \"text\", optional = true }, failing_tests = { type = \"text\", optional = true } }\ndedupe = \"signature\"\n";

/// The same queue without `dedupe`.
const PLAIN_FIXES: &str = "schema = 1\n[[queue]]\nname = \"fixes\"\nitem = { reason = { type = \"text\" }, class = { type = \"text\" }, signature = { type = \"text\" } }\n";

fn stop(run: &str, task: Option<&str>, reason: &str) -> StopFacts {
    StopFacts {
        run: Some(run.to_string()),
        workflow: Some("ship".to_string()),
        task: task.map(str::to_string),
        reason: reason.to_string(),
        class: "task".to_string(),
        source: StopSource::Halt,
        evidence: Some("hosted/evidence-run".to_string()),
        extra: bongos_hosted_model::healing::StopExtra::default(),
    }
}

pub(crate) fn local_queues(writer: &Arc<StateWriter>, text: &str) -> Queues {
    Queues::new(QueuesParts {
        project: "p".to_string(),
        writer: writer.clone(),
        book: book("p", text),
        secret_patterns: Vec::new(),
        item_scrub: None,
        now: clock(),
    })
    .with_tasks(Some(source()))
}

fn sink(writer: &Arc<StateWriter>) -> PoolsStopSink {
    PoolsStopSink::new(local_queues(writer, FIXES), "fixes", 20)
}

fn seq_of(writer: &StateWriter) -> Option<toml::Value> {
    writer
        .read(|read| read.kv(QUEUES_NAMESPACE).get(&seq_key("fixes")))
        .unwrap()
}

fn file(sink: &mut PoolsStopSink, stop: &StopFacts) -> Filed {
    sink.file(stop).expect("the stop is filed")
}

// An empty queue gets the first item, with every field of the stop, a stopped `before` link to
// its task, depth 1 and its first stop, all in the one push (links are off: the sink's own are
// not the setting's).
#[gpui::test]
async fn a_stop_files_an_item_with_every_field_and_the_link(_cx: &mut TestAppContext) {
    let bench = bench();
    let mut sink = sink(&bench.writer);
    let facts = stop("run-1", Some("t1"), "build failed");

    let filed = file(&mut sink, &facts);

    assert_eq!(filed.item, "fixes#1");
    assert!(filed.new);
    assert!(!filed.person);
    assert_eq!(filed.stops, 1);
    let stored = items(&bench.writer);
    assert_eq!(stored.len(), 1, "an empty queue got its first item");
    let item = &stored[0];
    assert_eq!(item.seq, 1);
    assert_eq!(
        item.fields,
        BTreeMap::from([
            ("run".to_string(), "run-1".to_string()),
            ("workflow".to_string(), "ship".to_string()),
            ("task".to_string(), "t1".to_string()),
            ("reason".to_string(), "build failed".to_string()),
            ("class".to_string(), "task".to_string()),
            ("signature".to_string(), facts.signature()),
            ("evidence".to_string(), "hosted/evidence-run".to_string()),
        ])
    );
    assert_eq!(item.before.len(), 1);
    assert_eq!(item.before[0].kind, LinkKind::Task);
    assert_eq!(item.before[0].id, "t1");
    assert!(item.before[0].stopped);
    assert!(item.after.is_empty());
    let healing = item.healing.as_ref().unwrap();
    assert_eq!((healing.depth, healing.count, healing.heals), (1, 1, 0));
    assert_eq!(healing.person, None);
    assert_eq!(healing.stops.len(), 1);
    assert_eq!(
        (
            healing.stops[0].run.as_str(),
            healing.stops[0].task.as_str(),
            healing.stops[0].at.as_str(),
            healing.stops[0].evidence.as_deref(),
        ),
        ("run-1", "t1", NOW, Some("hosted/evidence-run"))
    );
    assert!(item.is_takeable());
}

// A time-limit stop writes the run's name and its failing tests (the cut ones as "and N more"),
// and with a task still writes `task` and links it.
#[gpui::test]
async fn a_time_limit_stop_writes_the_run_name_and_failing_tests(_cx: &mut TestAppContext) {
    let bench = bench();
    let mut sink = sink(&bench.writer);
    let lines: Vec<String> = (0..60).map(|n| format!("crate::test_{n}")).collect();
    let (tests, more) = bongos_hosted_model::healing::cap_tests(&lines);
    let mut facts =
        StopFacts::time_limit("77", true, Some("nightly"), Some("t1"), StopSource::Halt);
    facts.extra.tests = tests;
    facts.extra.tests_more = more;

    file(&mut sink, &facts);

    let stored = items(&bench.writer);
    let item = &stored[0];
    assert_eq!(item.fields["run_name"], "nightly");
    assert_eq!(item.fields["task"], "t1");
    assert_eq!(item.fields["signature"], facts.signature());
    let shown = &item.fields["failing_tests"];
    assert!(shown.starts_with("crate::test_0\ncrate::test_1\n"));
    assert!(shown.ends_with("\ncrate::test_49\nand 10 more"), "{shown}");
    assert_eq!(item.before.len(), 1);
    assert_eq!(item.before[0].id, "t1");
    assert!(item.before[0].stopped);
}

// Lines past the byte bound of the field fold into the "and N more" count.
#[test]
fn failing_tests_stay_within_the_field_bound() {
    let mut facts = stop("r", None, "x");
    facts.extra.tests = vec!["t".repeat(203); 50];
    facts.extra.tests_more = 3;
    let text = crate::self_healing::PoolsStopSink::fields(&facts)
        .remove("failing_tests")
        .unwrap();
    assert!(text.len() < 2600, "{}", text.len());
    let kept = text.lines().count() - 1;
    assert_eq!(
        text.lines().last().unwrap(),
        format!("and {} more", 53 - kept)
    );
    assert!(stop("r", None, "x").extra.tests.is_empty());
    assert!(!PoolsStopSink::fields(&stop("r", None, "x")).contains_key("failing_tests"));
}

// A second stop with the same signature folds into the item: one item, two stops, the link once.
#[gpui::test]
async fn a_second_stop_with_the_same_signature_folds(_cx: &mut TestAppContext) {
    let bench = bench();
    let mut sink = sink(&bench.writer);
    let first = file(&mut sink, &stop("run-1", Some("t1"), "build failed"));
    let seq_before = seq_of(&bench.writer);

    let second = file(&mut sink, &stop("run-2", Some("t1"), "build failed"));

    assert!(first.new);
    assert!(!second.new, "the second stop folded");
    assert_eq!(second.item, first.item);
    assert_eq!(second.stops, 2);
    let stored = items(&bench.writer);
    assert_eq!(stored.len(), 1);
    let healing = stored[0].healing.as_ref().unwrap();
    assert_eq!(
        healing
            .stops
            .iter()
            .map(|entry| entry.run.as_str())
            .collect::<Vec<_>>(),
        ["run-1", "run-2"]
    );
    assert_eq!(stored[0].before.len(), 1, "the link is not doubled");
    assert_eq!(
        seq_of(&bench.writer),
        seq_before,
        "a fold bumps no sequence"
    );
    let other = file(&mut sink, &stop("run-3", Some("t1"), "another failure"));
    assert!(other.new, "another signature is another item");
    assert_eq!(other.item, "fixes#2");
}

// A stop with a task folds into a live Exhausted item: the answer is Ok, the item stays exhausted
// (it keeps holding) and its count and stops grow, though an exhausted item takes no links.
#[gpui::test]
async fn a_stop_folds_into_an_exhausted_item(_cx: &mut TestAppContext) {
    let bench = bench();
    let mut sink = sink(&bench.writer);
    let first = file(&mut sink, &stop("run-1", Some("t1"), "build failed"));
    let mut exhausted = items(&bench.writer).remove(0);
    exhausted.state = bongos_pools_model::ItemState::Exhausted;
    bench
        .writer
        .transact(|tx| crate::queues::put_item(tx, &exhausted))
        .unwrap();

    let second = file(&mut sink, &stop("run-2", Some("t1"), "build failed"));

    assert!(!second.new, "the stop folded");
    assert_eq!(second.item, first.item);
    assert_eq!(second.stops, 2);
    let stored = items(&bench.writer);
    assert_eq!(stored.len(), 1);
    assert_eq!(stored[0].state, bongos_pools_model::ItemState::Exhausted);
    assert_eq!(stored[0].healing.as_ref().unwrap().count, 2);
    assert_eq!(stored[0].healing.as_ref().unwrap().stops.len(), 2);
    assert_eq!(stored[0].before.len(), 1, "the link is not doubled");
}

// The `[self_healing] stops_kept` bound reaches the queues: the count is every stop, the list the
// newest ones.
#[gpui::test]
async fn stops_kept_bounds_the_stops_of_an_item(_cx: &mut TestAppContext) {
    let bench = bench();
    let mut sink = PoolsStopSink::new(local_queues(&bench.writer, FIXES), "fixes", 2);
    for run in ["run-1", "run-2", "run-3"] {
        file(&mut sink, &stop(run, Some("t1"), "build failed"));
    }
    let stored = items(&bench.writer);
    let healing = stored[0].healing.as_ref().unwrap();
    assert_eq!(healing.count, 3);
    assert_eq!(
        healing
            .stops
            .iter()
            .map(|entry| entry.run.as_str())
            .collect::<Vec<_>>(),
        ["run-2", "run-3"]
    );
}

// A stop only a person can answer is filed with the marking, answers `Filed.person` (its caller
// keeps today's person path) and no pull takes it.
#[gpui::test]
async fn a_person_only_stop_is_marked_and_not_takeable(_cx: &mut TestAppContext) {
    let bench = bench();
    let mut sink = sink(&bench.writer);

    let filed = file(&mut sink, &stop("run-1", Some("t1"), "missing_secret"));

    assert!(filed.person);
    assert!(filed.new);
    let stored = items(&bench.writer);
    assert_eq!(stored.len(), 1);
    let healing = stored[0].healing.as_ref().unwrap();
    assert_eq!(healing.person.as_deref(), Some("a secret or a purchase"));
    assert_eq!(healing.depth, 1);
    assert!(!stored[0].is_takeable());
    assert!(stored[0].before[0].stopped, "its task is still held");
}

fn deferred(stop_item: &str) -> StopFacts {
    StopFacts {
        source: StopSource::Deferred {
            stop_item: Some(stop_item.to_string()),
        },
        ..stop("run-1", Some("t1"), "deferred")
    }
}

// With unattended approvals on, a question with no default is filed with no marking and is
// takeable; off, it stays person-only.
#[gpui::test]
async fn unattended_approvals_file_a_question_with_no_default_takeable(_cx: &mut TestAppContext) {
    let on_bench = bench();
    let mut on = sink(&on_bench.writer).with_unattended_approvals(true);
    let filed = file(&mut on, &deferred("question-with-no-default"));
    assert!(!filed.person);
    let stored = items(&on_bench.writer);
    assert_eq!(stored[0].healing.as_ref().unwrap().person, None);
    assert!(stored[0].is_takeable());

    let other = bench();
    let mut off = sink(&other.writer);
    let filed = file(&mut off, &deferred("question-with-no-default"));
    assert!(filed.person);
    let stored = items(&other.writer);
    assert_eq!(
        stored[0].healing.as_ref().unwrap().person.as_deref(),
        Some("an approval, a gate or a question with no default")
    );
    assert!(!stored[0].is_takeable());
}

// A person-only stop folded into a live takeable item of the same signature marks that item as
// the person's: no pull takes it any more, and a later plain stop does not clear the mark.
#[gpui::test]
async fn a_person_only_stop_folded_into_a_takeable_item_makes_it_not_takeable(
    _cx: &mut TestAppContext,
) {
    let bench = bench();
    let facts = deferred("question-with-no-default");
    let mut attended = sink(&bench.writer).with_unattended_approvals(true);
    assert!(!file(&mut attended, &facts).person);
    assert!(items(&bench.writer)[0].is_takeable());

    let mut unattended_off = sink(&bench.writer);
    let filed = file(&mut unattended_off, &facts);
    assert!(filed.person);
    assert!(!filed.new, "folded into the item of the same signature");
    let stored = items(&bench.writer);
    assert_eq!(stored.len(), 1);
    assert_eq!(
        stored[0].healing.as_ref().unwrap().person.as_deref(),
        Some("an approval, a gate or a question with no default")
    );
    assert!(!stored[0].is_takeable());

    file(&mut attended, &facts);
    let stored = items(&bench.writer);
    assert!(stored[0].healing.as_ref().unwrap().person.is_some());
    assert!(!stored[0].is_takeable());
}

// With unattended approvals on, a secret, a protected path, a hosted declaration and a gate wait
// stay person-only; a third fix round is never person-only, on or off.
#[gpui::test]
async fn unattended_approvals_keep_the_other_person_only_stops(_cx: &mut TestAppContext) {
    let cases = [
        deferred("secret"),
        stop("run-1", Some("t1"), "missing_secret"),
        stop("run-1", Some("t1"), "protected_path"),
        stop("run-1", Some("t1"), "gate_cancelled"),
        stop("run-1", Some("t1"), "gate wait"),
    ];
    for facts in cases {
        for unattended in [true, false] {
            let bench = bench();
            let mut sink = sink(&bench.writer).with_unattended_approvals(unattended);
            let filed = file(&mut sink, &facts);
            assert!(filed.person, "{} unattended={unattended}", facts.reason);
            let stored = items(&bench.writer);
            assert!(stored[0].healing.as_ref().unwrap().person.is_some());
            assert!(!stored[0].is_takeable());
        }
    }
    for unattended in [true, false] {
        let bench = bench();
        let mut sink = sink(&bench.writer).with_unattended_approvals(unattended);
        let filed = file(&mut sink, &deferred("fix-rounds"));
        assert!(!filed.person, "unattended={unattended}");
        assert!(items(&bench.writer)[0].is_takeable());
    }
}

// A stop about the whole project has no task and links nothing.
#[gpui::test]
async fn a_stop_with_no_task_links_nothing(_cx: &mut TestAppContext) {
    let bench = bench();
    let mut sink = sink(&bench.writer);
    let mut facts = stop("run-1", None, "unknown run");
    facts.source = StopSource::Health(HealthStop::UnknownRun);

    let filed = file(&mut sink, &facts);

    assert!(filed.new);
    let stored = items(&bench.writer);
    assert!(stored[0].before.is_empty() && stored[0].after.is_empty());
    assert!(!stored[0].fields.contains_key("task"));
    assert_eq!(stored[0].healing.as_ref().unwrap().stops[0].task, "");
}

// A failed push answers Err and writes nothing: a task the graph does not know refuses the
// links, and neither an item nor the sequence is written.
#[gpui::test]
async fn a_failed_push_answers_err_and_writes_nothing(_cx: &mut TestAppContext) {
    let bench = bench();
    let mut sink = sink(&bench.writer);
    let seq_before = seq_of(&bench.writer);

    let error = sink
        .file(&stop("run-1", Some("no-such-task"), "build failed"))
        .unwrap_err();

    assert!(error.contains("no-such-task"), "{error}");
    assert!(items(&bench.writer).is_empty());
    assert_eq!(seq_of(&bench.writer), seq_before);
}

// The sink refuses to run on a queue that does not de-duplicate on `signature`, or that is not
// declared, and writes nothing.
#[gpui::test]
async fn a_queue_without_dedupe_signature_is_refused(_cx: &mut TestAppContext) {
    let bench = bench();
    let mut plain = PoolsStopSink::new(local_queues(&bench.writer, PLAIN_FIXES), "fixes", 20);
    let error = plain
        .file(&stop("run-1", Some("t1"), "build failed"))
        .unwrap_err();
    assert_eq!(error, DEDUPE_REQUIRED);
    assert_eq!(error, "the fix queue must declare dedupe = \"signature\"");

    let mut missing = PoolsStopSink::new(local_queues(&bench.writer, FIXES), "heals", 20);
    let error = missing
        .file(&stop("run-1", Some("t1"), "build failed"))
        .unwrap_err();
    assert!(error.contains("heals"), "{error}");
    assert!(items(&bench.writer).is_empty());
}

// While self-healing is off there is no sink, and the queues are not even asked for.
#[test]
fn off_gives_no_sink() {
    let off = SelfHealing::default();
    assert!(stop_sink_for(&off, false, || panic!("the queues are not asked for")).is_none());
    let mut named_but_off = SelfHealing::on_for_tests("fixes");
    named_but_off.enabled = false;
    assert!(stop_sink_for(&named_but_off, false, || panic!("not asked")).is_none());
}

// On, with the queues ready, there is a sink; with the queues not ready, none.
#[gpui::test]
async fn on_gives_a_sink_over_the_named_queue(_cx: &mut TestAppContext) {
    let bench = bench();
    let on = SelfHealing::on_for_tests("fixes");
    let mut sink = stop_sink_for(&on, false, || Some(local_queues(&bench.writer, FIXES)))
        .expect("a sink while self-healing is on");
    let filed = sink
        .file(&stop("run-1", Some("t1"), "build failed"))
        .unwrap();
    assert_eq!(filed.item, "fixes#1");
    assert!(stop_sink_for(&on, false, || None).is_none());
}

fn remote_queues(
    bench_writer: &Arc<StateWriter>,
    remote: &Arc<FakeRemote>,
    name: &str,
    clock_of: &Clock,
) -> Queues {
    remote_queues_over(bench_writer, remote, name, clock_of, FIXES)
}

/// [`remote_queues`] with the queues `text` declares.
fn remote_queues_over(
    bench_writer: &Arc<StateWriter>,
    remote: &Arc<FakeRemote>,
    name: &str,
    clock_of: &Clock,
    text: &str,
) -> Queues {
    let clock_of = clock_of.clone();
    let store = Arc::new(RemoteQueueStore::new(
        engine(name),
        remote.clone(),
        Arc::new(move || clock_of.seconds()),
        RetryPolicy::default(),
        Arc::new(InstantWaiter),
        600,
    ));
    let queues = RemoteQueues::default();
    queues.set("p", Some(store));
    local_queues(bench_writer, text).with_remote(queues.get("p"))
}

fn record(remote: &FakeRemote) -> QueueRecord {
    let body = remote
        .body(&queue_key("fixes").unwrap())
        .expect("the remote queue was written");
    toml::from_str(&body).unwrap()
}

// Two runners filing the same stop at once give one item: the loser of the swap re-reads, finds the
// winner's item and folds into it. The laptop's swap is held at the gate until the desk's has
// landed, so the order is the test's.
#[gpui::test]
async fn two_filers_of_one_signature_fold_into_one_item(cx: &mut TestAppContext) {
    let desk_bench = bench();
    let laptop_bench = bench();
    let remote = Arc::new(FakeRemote::default());
    let clock_of = Clock::new();
    let desk = PoolsStopSink::new(
        remote_queues(&desk_bench.writer, &remote, "desk", &clock_of),
        "fixes",
        20,
    );
    let laptop = Arc::new(PoolsStopSink::new(
        remote_queues(&laptop_bench.writer, &remote, "laptop", &clock_of),
        "fixes",
        20,
    ));

    let open = remote.gate_next_swap(&cx.background_executor);
    let racing = cx.foreground_executor().spawn({
        let laptop = laptop.clone();
        async move {
            laptop
                .file_stop(&stop("run-laptop", Some("t1"), "build failed"))
                .await
        }
    });
    cx.run_until_parked();
    let from_desk = desk
        .file_stop(&stop("run-desk", Some("t1"), "build failed"))
        .await
        .unwrap();
    open.send(()).unwrap();
    cx.run_until_parked();
    let from_laptop = racing.await.unwrap();

    assert_eq!(remote.lost_swaps(), 1);
    assert!(from_desk.new);
    assert!(!from_laptop.new, "the loser folded into the winner's item");
    assert_eq!(from_laptop.item, from_desk.item);
    let record = record(&remote);
    assert_eq!(record.items.len(), 1);
    let item: &Item = &record.items[0].item;
    let healing = item.healing.as_ref().unwrap();
    assert_eq!((healing.count, healing.depth), (2, 1));
    assert_eq!(healing.stops.len(), 2);
    assert_eq!(item.before.len(), 1);
    assert!(item.before[0].stopped);
    assert!(
        items(&desk_bench.writer).is_empty(),
        "nothing went to the local stores"
    );
    assert!(items(&laptop_bench.writer).is_empty());
}

/// The settings of a budget over `fixes` with `max_heals` = 2.
fn on() -> SelfHealing {
    let mut settings = SelfHealing::on_for_tests("fixes");
    settings.max_heals = 2;
    settings.stops_kept = 20;
    settings
}

/// The queues of the bench's local store, made again on every call (as the app's source does).
fn local_source(writer: &Arc<StateWriter>, text: &'static str) -> QueuesSource {
    let writer = writer.clone();
    Arc::new(move || Some(local_queues(&writer, text)))
}

/// The queues of the bench, under whatever remote authority `remotes` holds for the project at
/// the call (as the app's source does).
fn remote_source(writer: &Arc<StateWriter>, remotes: &RemoteQueues) -> QueuesSource {
    let writer = writer.clone();
    let remotes = remotes.clone();
    Arc::new(move || Some(local_queues(&writer, FIXES).with_remote(remotes.get("p"))))
}

/// The remote authorities of an engine named `name` over `remote`.
fn remotes_of(remote: &Arc<FakeRemote>, name: &str, clock_of: &Clock) -> RemoteQueues {
    let clock_of = clock_of.clone();
    let store = Arc::new(RemoteQueueStore::new(
        engine(name),
        remote.clone(),
        Arc::new(move || clock_of.seconds()),
        RetryPolicy::default(),
        Arc::new(InstantWaiter),
        600,
    ));
    let remotes = RemoteQueues::default();
    remotes.set("p", Some(store));
    remotes
}

fn budget(source: QueuesSource) -> PoolsHealBudget {
    PoolsHealBudget::new(source, on())
}

fn claim(item: &str, engine: &str, run: &str) -> HealClaim {
    HealClaim {
        item: item.to_string(),
        engine: engine.to_string(),
        run: run.to_string(),
    }
}

/// The claim the allowed begin `begun` made, checked to name `item`, `heals` and `engine`, with
/// a run id of its own.
#[track_caller]
fn allowed(begun: &HealBegin, item: &str, heals: u32, engine: &str) -> HealClaim {
    let HealBegin::Allowed {
        item: named,
        heals: counted,
        engine: by,
        run,
    } = begun
    else {
        panic!("expected an allowed begin, got {begun:?}");
    };
    assert_eq!(
        (named.as_str(), *counted, by.as_str()),
        (item, heals, engine)
    );
    assert!(run.starts_with("heal-"), "{run}");
    claim(named, by, run)
}

// The first heal of a stop files its item with one stop and one heal, claimed by a heal on the
// local engine (the one a local store's claims are made for), in the one push.
#[gpui::test]
async fn the_first_heal_files_the_item_with_one_heal_and_claims_it(_cx: &mut TestAppContext) {
    let bench = bench();
    let mut desk = budget(local_source(&bench.writer, FIXES));

    let begun = desk
        .begin_heal(&stop("run-1", Some("t1"), "build failed"))
        .unwrap();

    let began = allowed(&begun, "fixes#1", 1, LOCAL_ENGINE);
    let stored = items(&bench.writer);
    assert_eq!(stored.len(), 1);
    let healing = stored[0].healing.as_ref().unwrap();
    assert_eq!((healing.count, healing.heals, healing.depth), (1, 1, 1));
    assert_eq!(stored[0].state, ItemState::Claimed);
    assert_eq!(
        stored[0].claim.as_ref().unwrap().by,
        ClaimBy::Heal(LOCAL_ENGINE.to_string())
    );
    assert!(
        !stored[0].is_takeable(),
        "no lane takes an item a heal holds"
    );
    assert_eq!(stored[0].claim.as_ref().unwrap().run, began.run);
    assert_eq!(desk.heal_claims().unwrap(), vec![began]);
}

// With max_heals = 2 the third heal of one signature is spent: nothing is claimed or counted,
// the stop is still filed, and the item stays open for the fix workflow.
#[gpui::test]
async fn the_third_heal_of_one_signature_is_spent(_cx: &mut TestAppContext) {
    let bench = bench();
    let mut desk = budget(local_source(&bench.writer, FIXES));
    for heals in 1..=2 {
        let begun = desk
            .begin_heal(&stop(&format!("run-{heals}"), Some("t1"), "build failed"))
            .unwrap();
        let began = allowed(&begun, "fixes#1", heals, LOCAL_ENGINE);
        desk.end_heal(&began, false).unwrap();
    }

    let third = desk
        .begin_heal(&stop("run-3", Some("t1"), "build failed"))
        .unwrap();

    assert_eq!(
        third,
        HealBegin::Spent {
            item: "fixes#1".to_string(),
            heals: 2
        }
    );
    let stored = items(&bench.writer);
    let healing = stored[0].healing.as_ref().unwrap();
    assert_eq!((healing.count, healing.heals), (3, 2), "the stop is filed");
    assert!(stored[0].is_takeable(), "the fix workflow takes it");
    assert!(desk.heal_claims().unwrap().is_empty());
}

// A second engine on the same remote queue continues the count: the first engine's heal counted
// on the item, so the second gets the last heal and a third begin is spent. An engine ending a
// claim another engine holds writes nothing.
#[gpui::test]
async fn a_second_engine_continues_the_count(_cx: &mut TestAppContext) {
    let desk_bench = bench();
    let laptop_bench = bench();
    let remote = Arc::new(FakeRemote::default());
    let clock_of = Clock::new();
    let desk = budget(remote_source(
        &desk_bench.writer,
        &remotes_of(&remote, "desk", &clock_of),
    ));
    let laptop = budget(remote_source(
        &laptop_bench.writer,
        &remotes_of(&remote, "laptop", &clock_of),
    ));
    let first = desk
        .begin(&stop("run-1", Some("t1"), "build failed"))
        .await
        .unwrap();
    let first = allowed(&first, "fixes#1", 1, "desk");

    let held = laptop
        .begin(&stop("run-2", Some("t1"), "build failed"))
        .await
        .unwrap();
    assert_eq!(
        held,
        HealBegin::Held {
            item: "fixes#1".to_string(),
            heals: 1
        },
        "the desk's heal holds the item"
    );
    laptop
        .end(&claim("fixes#1", "laptop", &first.run), false)
        .await
        .expect("ending a claim another engine holds is a no-op");
    assert_eq!(record(&remote).items[0].item.state, ItemState::Claimed);
    assert!(laptop.claims().await.unwrap().is_empty());
    assert_eq!(desk.claims().await.unwrap(), vec![first.clone()]);
    desk.end(&first, false).await.unwrap();

    let second = laptop
        .begin(&stop("run-3", Some("t1"), "build failed"))
        .await
        .unwrap();
    let second = allowed(&second, "fixes#1", 2, "laptop");
    laptop.end(&second, false).await.unwrap();
    let third = desk
        .begin(&stop("run-4", Some("t1"), "build failed"))
        .await
        .unwrap();
    assert!(
        matches!(third, HealBegin::Spent { heals: 2, .. }),
        "{third:?}"
    );
}

// A failed heal releases its claim: the item is open, unclaimed and not done, so the fix workflow
// takes it; a heal that healed settles it as done. The claims are the production ones of a local
// store, by the local engine.
#[gpui::test]
async fn release_leaves_the_item_open_and_settle_ends_it(_cx: &mut TestAppContext) {
    let bench = bench();
    let mut desk = budget(local_source(&bench.writer, FIXES));
    let begun = desk
        .begin_heal(&stop("run-1", Some("t1"), "build failed"))
        .unwrap();
    let began = allowed(&begun, "fixes#1", 1, LOCAL_ENGINE);

    desk.end_heal(&began, false).unwrap();
    let released = items(&bench.writer).remove(0);
    assert_eq!(released.state, ItemState::Open);
    assert!(released.claim.is_none() && released.ended.is_none());
    assert!(released.is_takeable());
    assert_eq!(
        released.healing.as_ref().unwrap().heals,
        1,
        "the heal stays counted"
    );

    let again = desk
        .begin_heal(&stop("run-2", Some("t1"), "build failed"))
        .unwrap();
    let again = allowed(&again, "fixes#1", 2, LOCAL_ENGINE);
    desk.end_heal(&again, true).unwrap();
    let settled = items(&bench.writer).remove(0);
    assert_eq!(settled.state, ItemState::Done);
    assert!(settled.claim.is_none());
    assert_eq!(settled.ended.as_ref().unwrap().why, "healed");
    assert!(
        desk.end_heal(&claim("fixes#2", LOCAL_ENGINE, &again.run), true)
            .is_ok(),
        "no such claim: nothing written"
    );
    assert!(
        desk.end_heal(&claim("fixes", LOCAL_ENGINE, &again.run), false)
            .is_err(),
        "not a queue item"
    );
}

// The end of an earlier claim (a stale `budget/` row, say) leaves a later claim of the same engine
// on the same item as it is: only the end that names the later claim's run id releases it. Both
// on a local store and on a remote authority.
#[gpui::test]
async fn an_end_of_an_earlier_claim_leaves_a_later_claim_of_the_same_engine(
    _cx: &mut TestAppContext,
) {
    let bench = bench();
    let desk = budget(local_source(&bench.writer, FIXES));
    let remote_bench = self::bench();
    let remote = Arc::new(FakeRemote::default());
    let clock_of = Clock::new();
    let shared = budget(remote_source(
        &remote_bench.writer,
        &remotes_of(&remote, "desk", &clock_of),
    ));
    for (budget, engine) in [(&desk, LOCAL_ENGINE), (&shared, "desk")] {
        let first = budget
            .begin(&stop("run-1", Some("t1"), "build failed"))
            .await
            .unwrap();
        let first = allowed(&first, "fixes#1", 1, engine);
        budget.end(&first, false).await.unwrap();
        let later = budget
            .begin(&stop("run-2", Some("t1"), "build failed"))
            .await
            .unwrap();
        let later = allowed(&later, "fixes#1", 2, engine);
        assert_ne!(first.run, later.run);

        budget.end(&first, true).await.unwrap();

        assert_eq!(budget.claims().await.unwrap(), vec![later.clone()]);
        budget.end(&later, false).await.unwrap();
        assert!(budget.claims().await.unwrap().is_empty());
    }
    let stored = items(&bench.writer).remove(0);
    assert_eq!(
        stored.state,
        ItemState::Open,
        "never settled by the stale end"
    );
    let record = record(&remote);
    assert_eq!(record.items[0].item.state, ItemState::Open);
    assert!(record.items[0].holder.is_none());
}

// A claim ends through the queue and engine it was made with, whatever the settings say now:
// with self-healing turned off, or the settings naming another queue, the claim still ends; the
// begins of a budget that is off are refused without asking for the queues.
#[gpui::test]
async fn a_claim_ends_under_the_settings_it_was_made_with(_cx: &mut TestAppContext) {
    let bench = bench();
    let mut desk = budget(local_source(&bench.writer, FIXES));
    let begun = desk
        .begin_heal(&stop("run-1", Some("t1"), "build failed"))
        .unwrap();
    let began = allowed(&begun, "fixes#1", 1, LOCAL_ENGINE);

    let mut off = heal_budget_for(&SelfHealing::default(), Arc::new(|| panic!("not asked")));
    assert_eq!(
        off.begin_heal(&stop("run-2", Some("t1"), "build failed"))
            .unwrap_err(),
        "self-healing is off"
    );
    let mut elsewhere = on();
    elsewhere.queue = Some("other".to_string());
    let mut moved = heal_budget_for(&elsewhere, local_source(&bench.writer, FIXES));

    moved.end_heal(&began, false).unwrap();

    let released = items(&bench.writer).remove(0);
    assert_eq!(released.state, ItemState::Open);
    assert!(released.claim.is_none());
}

// While the queues are not ready a begin and an end both fail, and nothing is written: the claim
// stays for the coordinator's next sweep.
#[gpui::test]
async fn a_budget_whose_queues_are_not_ready_writes_nothing(_cx: &mut TestAppContext) {
    let bench = bench();
    let mut desk = budget(local_source(&bench.writer, FIXES));
    desk.begin_heal(&stop("run-1", Some("t1"), "build failed"))
        .unwrap();
    let mut not_ready = heal_budget_for(&on(), Arc::new(|| None));

    assert!(
        not_ready
            .begin_heal(&stop("run-2", Some("t1"), "build failed"))
            .is_err()
    );
    assert!(
        not_ready
            .end_heal(&claim("fixes#1", LOCAL_ENGINE, "heal-1"), false)
            .is_err()
    );
    assert!(not_ready.heal_claims().is_err());
    let stored = items(&bench.writer).remove(0);
    assert_eq!(stored.state, ItemState::Claimed);
    assert_eq!(stored.healing.as_ref().unwrap().count, 1);
}

// The budget reads its queues on every call: a remote authority opened after the budget was made
// is the one the next begin writes to, with the remote engine's claim, and the claim made before
// it opened still ends locally with the engine it names.
#[gpui::test]
async fn the_budget_follows_the_remote_authority(_cx: &mut TestAppContext) {
    let bench = bench();
    let remote = Arc::new(FakeRemote::default());
    let clock_of = Clock::new();
    let remotes = RemoteQueues::default();
    let desk = budget(remote_source(&bench.writer, &remotes));
    let local = desk
        .begin(&stop("run-1", Some("t1"), "build failed"))
        .await
        .unwrap();
    let local = allowed(&local, "fixes#1", 1, LOCAL_ENGINE);

    remotes.set("p", remotes_of(&remote, "desk", &clock_of).get("p"));
    let shared = desk
        .begin(&stop("run-2", Some("t2"), "build failed"))
        .await
        .unwrap();

    allowed(&shared, "fixes#1", 1, "desk");
    assert_eq!(
        record(&remote).items[0].holder.as_ref().map(|e| e.as_str()),
        Some("desk")
    );
    remotes.set("p", None);
    desk.end(&local, false).await.unwrap();
    assert_eq!(items(&bench.writer)[0].state, ItemState::Open);
}

// A failed begin files nothing new: a queue that does not de-duplicate on the signature refuses,
// and no item or sequence is written.
#[gpui::test]
async fn a_failed_begin_files_nothing(_cx: &mut TestAppContext) {
    let bench = bench();
    let mut plain = budget(local_source(&bench.writer, PLAIN_FIXES));
    let seq_before = seq_of(&bench.writer);

    let error = plain
        .begin_heal(&stop("run-1", Some("t1"), "build failed"))
        .unwrap_err();

    assert_eq!(error, DEDUPE_REQUIRED);
    assert!(items(&bench.writer).is_empty());
    assert_eq!(seq_of(&bench.writer), seq_before);
}

// The budget takes `max_heals` from the settings.
#[gpui::test]
async fn the_budget_follows_the_settings(_cx: &mut TestAppContext) {
    let bench = bench();
    let mut one = SelfHealing::on_for_tests("fixes");
    one.max_heals = 1;
    let mut budget = heal_budget_for(&one, local_source(&bench.writer, FIXES));
    let begun = budget
        .begin_heal(&stop("run-1", Some("t1"), "build failed"))
        .unwrap();
    let began = allowed(&begun, "fixes#1", 1, LOCAL_ENGINE);
    budget.end_heal(&began, false).unwrap();
    assert!(matches!(
        budget
            .begin_heal(&stop("run-2", Some("t1"), "build failed"))
            .unwrap(),
        HealBegin::Spent { heals: 1, .. }
    ));
}

// Two engines on a remote authority racing for the last heal: the desk's swap lands first and
// gets it; the laptop's swap is lost, decided again on the new read, and is spent. Only one
// heal is counted past the first.
#[gpui::test]
async fn two_engines_never_both_get_the_last_heal(cx: &mut TestAppContext) {
    let desk_bench = bench();
    let laptop_bench = bench();
    let remote = Arc::new(FakeRemote::default());
    let clock_of = Clock::new();
    let desk = budget(remote_source(
        &desk_bench.writer,
        &remotes_of(&remote, "desk", &clock_of),
    ));
    let laptop = Arc::new(budget(remote_source(
        &laptop_bench.writer,
        &remotes_of(&remote, "laptop", &clock_of),
    )));
    let first = desk
        .begin(&stop("run-1", Some("t1"), "build failed"))
        .await
        .unwrap();
    let first = allowed(&first, "fixes#1", 1, "desk");
    desk.end(&first, false).await.unwrap();

    let open = remote.gate_next_swap(&cx.background_executor);
    let racing = cx.foreground_executor().spawn({
        let laptop = laptop.clone();
        async move {
            laptop
                .begin(&stop("run-laptop", Some("t1"), "build failed"))
                .await
        }
    });
    cx.run_until_parked();
    let from_desk = desk
        .begin(&stop("run-desk", Some("t1"), "build failed"))
        .await
        .unwrap();
    open.send(()).unwrap();
    cx.run_until_parked();
    let from_laptop = racing.await.unwrap();

    assert_eq!(remote.lost_swaps(), 1);
    let from_desk = allowed(&from_desk, "fixes#1", 2, "desk");
    assert!(
        matches!(from_laptop, HealBegin::Spent { heals: 2, .. }),
        "{from_laptop:?}"
    );
    let record = record(&remote);
    assert_eq!(record.items.len(), 1);
    let item = &record.items[0];
    assert_eq!(item.item.healing.as_ref().unwrap().heals, 2);
    assert_eq!(
        item.item.healing.as_ref().unwrap().count,
        3,
        "every stop is filed"
    );
    assert_eq!(
        item.holder.as_ref().map(|engine| engine.as_str()),
        Some("desk")
    );

    // The desk's heal fails: the item is open on the remote again, held by nobody.
    desk.end(&from_desk, false).await.unwrap();
    let record = self::record(&remote);
    assert!(record.items[0].holder.is_none());
    assert_eq!(record.items[0].item.state, ItemState::Open);
    assert!(record.items[0].item.claim.is_none());
}

/// [`FIXES`] that also declares the fields of a stop's task branch.
fn branch_fixes() -> String {
    FIXES.replace(
        "failing_tests = { type = \"text\", optional = true } }",
        "failing_tests = { type = \"text\", optional = true }, branch = { type = \"text\", optional = true }, snapshot = { type = \"text\", optional = true }, node = { type = \"text\", optional = true }, failing_output = { type = \"text\", optional = true } }",
    )
}

/// The settings of a sink over `fixes` with fixes on task branches, keeping 1 KiB of output.
fn branch_on() -> SelfHealing {
    let mut settings = SelfHealing::on_for_tests("fixes").with_branch_fix();
    settings.evidence_value_kib = 1;
    settings
}

/// The task branch a run of `t1` left behind, at `snapshot`.
fn task_branch(run: &str, snapshot: &str, discarded: Option<&str>) -> TaskBranch {
    TaskBranch {
        task: "t1".to_string(),
        branch: "task/t1".to_string(),
        base: Some("main".to_string()),
        tip: format!("tip-{snapshot}"),
        snapshot: Some(snapshot.to_string()),
        node: Some("checks".to_string()),
        run: run.to_string(),
        discarded: discarded.map(str::to_string),
    }
}

/// Output of 1601 bytes whose byte 1024 falls inside a two-byte char.
fn long_output() -> String {
    format!("a{}", "é".repeat(800))
}

/// A stop of `t1` that left `branch` behind, with [`long_output`] as its failing output.
fn branch_stop(run: &str, branch: Option<TaskBranch>) -> StopFacts {
    let mut facts = stop(run, Some("t1"), "build failed");
    facts.extra.branch = branch;
    facts.extra.failing_output = Some(long_output());
    facts
}

/// A sink of `settings` over a remote authority `remote` seen from the engine `name`.
fn remote_sink(
    writer: &Arc<StateWriter>,
    remote: &Arc<FakeRemote>,
    name: &str,
    clock_of: &Clock,
    settings: &SelfHealing,
) -> PoolsStopSink {
    let queues = remote_queues_over(writer, remote, name, clock_of, &branch_fixes());
    PoolsStopSink::from_settings(queues, settings, false).expect("self-healing is on")
}

/// The one item of the remote fix queue.
fn remote_item(remote: &FakeRemote) -> Item {
    let record = record(remote);
    assert_eq!(record.items.len(), 1);
    record.items[0].item.clone()
}

// Under the branch rule a stop that left a task branch files a new item holding the stop's
// branch record, in the swap that files it, and the branch fields beside the others.
#[gpui::test]
async fn branch_stop_files_branch_record(_cx: &mut TestAppContext) {
    let bench = bench();
    let remote = Arc::new(FakeRemote::default());
    let clock_of = Clock::new();
    let sink = remote_sink(&bench.writer, &remote, "desk", &clock_of, &branch_on());
    let branch = task_branch("run-1", "snap-1", None);

    let filed = sink
        .file_stop(&branch_stop("run-1", Some(branch.clone())))
        .await
        .unwrap();

    assert!(filed.new);
    let item = remote_item(&remote);
    assert_eq!(item.healing.as_ref().unwrap().branch, Some(branch));
    assert_eq!(item.fields["branch"], "task/t1");
    assert_eq!(item.fields["snapshot"], "snap-1");
    assert_eq!(item.fields["node"], "checks");
    let output = &item.fields["failing_output"];
    assert_eq!(output.len(), 1023, "cut to 1 KiB on a char boundary");
    assert!(long_output().starts_with(output.as_str()));
    assert!(
        items(&bench.writer).is_empty(),
        "nothing went to the local store"
    );
}

// Stops of one signature fold into one item, and the branch record is the newest stop's: its
// snapshot replaces the older one and its empty `discarded` clears the older reason. A stop with
// no branch keeps the record. Of two racing filers the one whose swap applies last wins.
#[gpui::test]
async fn fold_keeps_newest_snapshot(cx: &mut TestAppContext) {
    let desk_bench = bench();
    let laptop_bench = bench();
    let remote = Arc::new(FakeRemote::default());
    let clock_of = Clock::new();
    let desk = remote_sink(&desk_bench.writer, &remote, "desk", &clock_of, &branch_on());
    let laptop = Arc::new(remote_sink(
        &laptop_bench.writer,
        &remote,
        "laptop",
        &clock_of,
        &branch_on(),
    ));

    let first = task_branch("run-1", "snap-1", Some("the checks failed"));
    desk.file_stop(&branch_stop("run-1", Some(first)))
        .await
        .unwrap();
    let second = task_branch("run-2", "snap-2", None);
    let folded = desk
        .file_stop(&branch_stop("run-2", Some(second.clone())))
        .await
        .unwrap();

    assert!(!folded.new, "the second stop folded");
    let item = remote_item(&remote);
    let healing = item.healing.as_ref().unwrap();
    assert_eq!(healing.count, 2);
    assert_eq!(healing.branch, Some(second.clone()));
    assert_eq!(healing.branch.as_ref().unwrap().discarded, None);
    assert_eq!(item.fields["snapshot"], "snap-2");

    let mut plain = branch_stop("run-3", None);
    plain.extra.failing_output = None;
    desk.file_stop(&plain).await.unwrap();
    let item = remote_item(&remote);
    assert_eq!(item.healing.as_ref().unwrap().count, 3);
    assert_eq!(item.healing.as_ref().unwrap().branch, Some(second));
    assert_eq!(item.fields["snapshot"], "snap-2");

    // The laptop reads first, but its swap is held until the desk's has landed: it is applied
    // last, so its snapshot is the newest.
    let open = remote.gate_next_swap(&cx.background_executor);
    let racing = cx.foreground_executor().spawn({
        let laptop = laptop.clone();
        async move {
            let late = task_branch("run-laptop", "snap-laptop", None);
            laptop
                .file_stop(&branch_stop("run-laptop", Some(late)))
                .await
        }
    });
    cx.run_until_parked();
    desk.file_stop(&branch_stop(
        "run-desk",
        Some(task_branch("run-desk", "snap-desk", None)),
    ))
    .await
    .unwrap();
    open.send(()).unwrap();
    cx.run_until_parked();
    assert!(!racing.await.unwrap().new);

    assert_eq!(remote.lost_swaps(), 1);
    let item = remote_item(&remote);
    let healing = item.healing.as_ref().unwrap();
    assert_eq!(healing.count, 5);
    assert_eq!(
        healing.branch,
        Some(task_branch("run-laptop", "snap-laptop", None))
    );
    assert_eq!(item.fields["snapshot"], "snap-laptop");
}

// With branch fixes off, or with the queues in a local store, the same stop files an item with no
// branch record and the fields of today.
#[gpui::test]
async fn off_or_local_files_as_today(_cx: &mut TestAppContext) {
    let facts = branch_stop("run-1", Some(task_branch("run-1", "snap-1", None)));
    let today = PoolsStopSink::fields(&facts);
    assert!(!today.contains_key("branch"));
    assert!(!today.contains_key("failing_output"));

    let remote_bench = bench();
    let remote = Arc::new(FakeRemote::default());
    let clock_of = Clock::new();
    let mut off = branch_on();
    off.branch_fix = false;
    let sink = remote_sink(&remote_bench.writer, &remote, "desk", &clock_of, &off);
    assert!(sink.file_stop(&facts).await.unwrap().new);
    let item = remote_item(&remote);
    assert_eq!(item.healing.as_ref().unwrap().branch, None);
    assert_eq!(item.fields, today);

    let local_bench = bench();
    let text = branch_fixes();
    let local = PoolsStopSink::from_settings(
        local_queues(&local_bench.writer, &text),
        &branch_on(),
        false,
    )
    .unwrap();
    assert!(local.file_stop(&facts).await.unwrap().new);
    let stored = items(&local_bench.writer);
    assert_eq!(stored.len(), 1);
    assert_eq!(stored[0].healing.as_ref().unwrap().branch, None);
    assert_eq!(stored[0].fields, today);
}

// Under the rule the fields `bongos queue list` shows of the item hold the branch, the snapshot,
// the node and the failing output; a queue that does not declare them still takes the stop.
#[gpui::test]
async fn queue_list_fields_show_branch(_cx: &mut TestAppContext) {
    let desk_bench = bench();
    let remote = Arc::new(FakeRemote::default());
    let clock_of = Clock::new();
    let sink = remote_sink(&desk_bench.writer, &remote, "desk", &clock_of, &branch_on());
    let facts = branch_stop("run-1", Some(task_branch("run-1", "snap-1", None)));
    sink.file_stop(&facts).await.unwrap();

    let item = remote_item(&remote);
    let listed: Vec<&str> = item.fields.keys().map(String::as_str).collect();
    for name in crate::queues::BRANCH_FIELDS {
        assert!(listed.contains(&name), "{name} is listed: {listed:?}");
    }
    let mut expected = PoolsStopSink::fields(&facts);
    expected.extend(PoolsStopSink::branch_fields(&facts, 1));
    assert_eq!(item.fields, expected);

    let bare_bench = bench();
    let bare_remote = Arc::new(FakeRemote::default());
    let queues = remote_queues(&bare_bench.writer, &bare_remote, "desk", &clock_of);
    let bare = PoolsStopSink::from_settings(queues, &branch_on(), false).unwrap();
    bare.file_stop(&facts).await.unwrap();
    let item = remote_item(&bare_remote);
    assert_eq!(item.fields, PoolsStopSink::fields(&facts));
    assert!(item.healing.as_ref().unwrap().branch.is_some());
}
