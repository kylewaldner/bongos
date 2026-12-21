//! The fix-queue sink over real queues: locally in a state store, and on a remote authority kept
//! in memory. The clock is the queues' injected one; nothing sleeps, and each test has its own
//! store.

use std::collections::BTreeMap;
use std::sync::Arc;

use bongos_hosted_model::SelfHealing;
use bongos_hosted_model::healing::{Filed, HealthStop, StopFacts, StopSink, StopSource};
use bongos_pools_model::{Item, LinkKind, QUEUES_NAMESPACE, seq_key};
use bongos_project_repo::StateWriter;
use bongos_project_repo_model::authority::RetryPolicy;
use gpui::TestAppContext;

use crate::queue_links_tests::{bench, source};
use crate::queues::{Queues, QueuesParts, RemoteQueues};
use crate::queues_tests::{NOW, book, clock, items};
use crate::remote_queues::{QueueRecord, RemoteQueueStore, queue_key};
use crate::remote_test_support::{Clock, FakeRemote, InstantWaiter, engine};
use crate::self_healing::{DEDUPE_REQUIRED, PoolsStopSink, stop_sink_for};

/// A fix queue de-duplicating on `signature`, with the fields a stop is filed with.
const FIXES: &str = "schema = 1\n[[queue]]\nname = \"fixes\"\nitem = { run = { type = \"text\", optional = true }, workflow = { type = \"text\", optional = true }, task = { type = \"text\", optional = true }, reason = { type = \"text\" }, class = { type = \"text\" }, signature = { type = \"text\" }, evidence = { type = \"text\", optional = true } }\ndedupe = \"signature\"\n";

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
    }
}

fn local_queues(writer: &Arc<StateWriter>, text: &str) -> Queues {
    Queues::new(QueuesParts {
        project: "p".to_string(),
        writer: writer.clone(),
        book: book("p", text),
        secret_patterns: Vec::new(),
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
    assert!(stop_sink_for(&off, || panic!("the queues are not asked for")).is_none());
    let mut named_but_off = SelfHealing::on_for_tests("fixes");
    named_but_off.enabled = false;
    assert!(stop_sink_for(&named_but_off, || panic!("not asked")).is_none());
}

// On, with the queues ready, there is a sink; with the queues not ready, none.
#[gpui::test]
async fn on_gives_a_sink_over_the_named_queue(_cx: &mut TestAppContext) {
    let bench = bench();
    let on = SelfHealing::on_for_tests("fixes");
    let mut sink = stop_sink_for(&on, || Some(local_queues(&bench.writer, FIXES)))
        .expect("a sink while self-healing is on");
    let filed = sink
        .file(&stop("run-1", Some("t1"), "build failed"))
        .unwrap();
    assert_eq!(filed.item, "fixes#1");
    assert!(stop_sink_for(&on, || None).is_none());
}

fn remote_queues(
    bench_writer: &Arc<StateWriter>,
    remote: &Arc<FakeRemote>,
    name: &str,
    clock_of: &Clock,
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
    local_queues(bench_writer, FIXES).with_remote(queues.get("p"))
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
