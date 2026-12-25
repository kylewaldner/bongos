//! A workflow step's push over real queues, locally in a state store and on a remote authority
//! kept in memory. The clocks are injected; nothing sleeps, and each test has its own store.

use std::collections::BTreeMap;
use std::rc::Rc;
use std::sync::Arc;

use bongos_project_repo::StateWriter;
use bongos_project_repo_model::authority::RetryPolicy;
use bongos_workflow::WorkflowsSettings;
use bongos_workflow::project_writes::queue_push_sink;
use bongos_workflow::project_writes::{QueuePushSink, StepPush, StepPushReceipt, StepPushRefusal};
use gpui::{App, BorrowAppContext as _, TestAppContext};
use settings::{Settings as _, SettingsStore};

use crate::queue_links_tests::bench;
use crate::queues::{Queues, QueuesParts, RemoteQueues};
use crate::queues_tests::{book, clock, items};
use crate::remote_queues::{RemoteQueueStore, queue_key};
use crate::remote_test_support::{Clock, FakeRemote, InstantWaiter, engine};
use crate::step_push::PoolsQueuePush;

/// `fixes` de-duplicating on `signature`, with a required `test` and an optional `run`.
const FIXES: &str = "schema = 1\n[[queue]]\nname = \"fixes\"\nitem = { test = { type = \"text\" }, signature = { type = \"text\" }, run = { type = \"text\", optional = true } }\ndedupe = \"signature\"\n";

const BY: &str = "workflow triage run r1 step push";

fn queues_of(writer: &Arc<StateWriter>) -> Queues {
    queues_declaring(writer, FIXES)
}

fn queues_declaring(writer: &Arc<StateWriter>, declaration: &str) -> Queues {
    Queues::new(QueuesParts {
        project: "p".to_string(),
        writer: writer.clone(),
        book: book("p", declaration),
        secret_patterns: vec!["token=[a-z]+".to_string()],
        item_scrub: None,
        now: clock(),
    })
    .with_links(true)
}

fn sink_over(make: impl Fn() -> Queues + 'static) -> PoolsQueuePush {
    PoolsQueuePush::new(Rc::new(move |_queue: &str, _cx: &App| Ok(make())))
}

fn local_sink(writer: &Arc<StateWriter>) -> PoolsQueuePush {
    let writer = writer.clone();
    sink_over(move || queues_of(&writer))
}

fn push_of(signature: &str, extra: &[(&str, &str)]) -> StepPush {
    let mut fields = BTreeMap::from([
        ("test".to_string(), "t".to_string()),
        ("signature".to_string(), signature.to_string()),
    ]);
    fields.extend(extra.iter().map(|(k, v)| (k.to_string(), v.to_string())));
    StepPush {
        queue: "fixes".to_string(),
        fields,
        before: Vec::new(),
        after: Vec::new(),
        areas: Vec::new(),
        paths: Vec::new(),
        unattended: false,
        by: BY.to_string(),
    }
}

fn refusal(result: Result<StepPushReceipt, StepPushRefusal>) -> String {
    match result.unwrap_err() {
        StepPushRefusal::Refused { reason } => reason,
        StepPushRefusal::Off => panic!("the push was refused as off"),
    }
}

// A valid push adds one item, written by the step.
#[gpui::test]
async fn step_push_adds_a_valid_item(cx: &mut TestAppContext) {
    let bench = bench();
    let sink = local_sink(&bench.writer);

    let receipt = cx
        .update(|cx| sink.push(push_of("sig-a", &[]), cx))
        .await
        .unwrap();

    assert_eq!(
        receipt,
        StepPushReceipt::Added {
            item: "fixes#1".to_string()
        }
    );
    let stored = items(&bench.writer);
    assert_eq!(stored.len(), 1);
    assert_eq!(stored[0].pushed.by, BY);
}

// A push that names areas and paths stores both as given with the note "areas given"; a push
// that names neither notes that none were given.
#[gpui::test]
async fn step_push_stores_given_lists_with_a_note(cx: &mut TestAppContext) {
    let bench = bench();
    let sink = local_sink(&bench.writer);
    let mut given = push_of("sig-a", &[]);
    given.areas = vec!["editor".to_string(), "ui".to_string()];
    given.paths = vec!["crates/foo/**".to_string()];
    cx.update(|cx| sink.push(given, cx)).await.unwrap();
    cx.update(|cx| sink.push(push_of("sig-b", &[]), cx))
        .await
        .unwrap();

    let stored = items(&bench.writer);
    assert_eq!(stored[0].areas, ["editor", "ui"]);
    assert_eq!(stored[0].paths, ["crates/foo/**"]);
    assert_eq!(stored[0].scope.as_ref().unwrap().to_string(), "areas given");
    assert!(stored[1].areas.is_empty() && stored[1].paths.is_empty());
    assert_eq!(
        stored[1].scope.as_ref().unwrap().to_string(),
        "no areas: none were given"
    );
}

// An identical push folds into the original, and two at once give one item and one fold.
#[gpui::test]
async fn step_push_folds_a_duplicate(cx: &mut TestAppContext) {
    let bench = bench();
    let sink = local_sink(&bench.writer);
    let first = cx
        .update(|cx| sink.push(push_of("sig-a", &[]), cx))
        .await
        .unwrap();
    let again = cx
        .update(|cx| sink.push(push_of("sig-a", &[]), cx))
        .await
        .unwrap();
    assert_eq!(
        first,
        StepPushReceipt::Added {
            item: "fixes#1".to_string()
        }
    );
    assert_eq!(
        again,
        StepPushReceipt::Folded {
            item: "fixes#1".to_string()
        }
    );

    let racing = cx.update(|cx| {
        (
            sink.push(push_of("sig-b", &[]), cx),
            sink.push(push_of("sig-b", &[]), cx),
        )
    });
    cx.run_until_parked();
    let (one, two) = (racing.0.await.unwrap(), racing.1.await.unwrap());
    let (added, folded) = match (&one, &two) {
        (StepPushReceipt::Added { item: a }, StepPushReceipt::Folded { item: f })
        | (StepPushReceipt::Folded { item: f }, StepPushReceipt::Added { item: a }) => (a, f),
        other => panic!("expected one add and one fold, got {other:?}"),
    };
    assert_eq!(folded, added, "the fold names the item the add returned");
    assert_eq!(items(&bench.writer).len(), 2, "one item per signature");
}

// An unknown field and a missing required one are refused with the reason the push gives.
#[gpui::test]
async fn step_push_refuses_unknown_and_missing_fields(cx: &mut TestAppContext) {
    let bench = bench();
    let queues = queues_of(&bench.writer);
    let sink = local_sink(&bench.writer);

    let unknown = push_of("sig-a", &[("surprise", "x")]);
    let expected = queues
        .check_push("fixes", &unknown.fields, &Default::default())
        .unwrap_err()
        .to_string();
    let reason = refusal(cx.update(|cx| sink.push(unknown, cx)).await);
    assert_eq!(reason, expected);
    assert!(reason.contains("surprise"), "{reason}");

    let mut missing = push_of("sig-a", &[]);
    missing.fields.remove("test");
    let expected = queues
        .check_push("fixes", &missing.fields, &Default::default())
        .unwrap_err()
        .to_string();
    let reason = refusal(cx.update(|cx| sink.push(missing, cx)).await);
    assert_eq!(reason, expected);
    assert!(reason.contains("test"), "{reason}");
    assert!(items(&bench.writer).is_empty());
}

// A link to an item that is not there is refused, and nothing is written.
#[gpui::test]
async fn step_push_refuses_a_bad_link(cx: &mut TestAppContext) {
    let bench = bench();
    let sink = local_sink(&bench.writer);

    let mut linked = push_of("sig-a", &[]);
    linked.before = vec!["fixes#9".to_string()];
    let reason = refusal(cx.update(|cx| sink.push(linked, cx)).await);
    assert!(reason.contains("fixes#9"), "{reason}");
    assert!(items(&bench.writer).is_empty(), "nothing was written");
}

// A queue the project does not declare is refused by name.
#[gpui::test]
async fn step_push_refuses_an_undeclared_queue(cx: &mut TestAppContext) {
    let bench = bench();
    let sink = local_sink(&bench.writer);

    let mut elsewhere = push_of("sig-a", &[]);
    elsewhere.queue = "heals".to_string();
    let reason = refusal(cx.update(|cx| sink.push(elsewhere, cx)).await);
    assert!(reason.contains("heals"), "{reason}");
    assert!(items(&bench.writer).is_empty());
}

fn remote_sink(writer: &Arc<StateWriter>, remote: &Arc<FakeRemote>, name: &str) -> PoolsQueuePush {
    let clock_of = Clock::new();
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
    let writer = writer.clone();
    sink_over(move || queues_of(&writer).with_remote(remotes.get("p")))
}

// On a remote queue the item lands in the remote and not in the local store, and an unreachable
// remote is refused after the store's own retries, with nothing written.
#[gpui::test]
async fn step_push_writes_a_remote_queue_through_push_shared(cx: &mut TestAppContext) {
    let bench = bench();
    let remote = Arc::new(FakeRemote::default());
    let sink = remote_sink(&bench.writer, &remote, "desk");

    let receipt = cx
        .update(|cx| sink.push(push_of("sig-a", &[]), cx))
        .await
        .unwrap();
    assert_eq!(
        receipt,
        StepPushReceipt::Added {
            item: "fixes#1".to_string()
        }
    );
    assert!(remote.body(&queue_key("fixes").unwrap()).is_some());
    assert!(items(&bench.writer).is_empty(), "nothing went local");

    remote.set_unreachable(true);
    let reads = remote.reads();
    let reason = refusal(cx.update(|cx| sink.push(push_of("sig-b", &[]), cx)).await);
    assert!(!reason.is_empty());
    assert!(remote.reads() > reads, "the remote was tried");
    remote.set_unreachable(false);
    let again = cx
        .update(|cx| sink.push(push_of("sig-b", &[]), cx))
        .await
        .unwrap();
    assert_eq!(
        again,
        StepPushReceipt::Added {
            item: "fixes#2".to_string()
        },
        "the refused push wrote nothing"
    );
}

// A step's `unattended = true` is the item's own choice; `false` states none.
#[gpui::test]
async fn step_push_maps_the_unattended_flag(cx: &mut TestAppContext) {
    let bench = bench();
    let declaration = format!("{FIXES}unattended = true\n");
    let writer = bench.writer.clone();
    let sink = sink_over(move || queues_declaring(&writer, &declaration));

    let mut chosen = push_of("sig-a", &[]);
    chosen.unattended = true;
    cx.update(|cx| sink.push(chosen, cx)).await.unwrap();
    cx.update(|cx| sink.push(push_of("sig-b", &[]), cx))
        .await
        .unwrap();

    let stored = items(&bench.writer);
    assert_eq!(stored.len(), 2);
    assert_eq!(stored[0].unattended, Some(true));
    assert_eq!(stored[1].unattended, None, "the queue's default stands");
}

fn set_project_writes(cx: &mut TestAppContext, on: bool) {
    cx.update(|cx| {
        if !cx.has_global::<SettingsStore>() {
            let store = SettingsStore::test(cx);
            cx.set_global(store);
            WorkflowsSettings::register(cx);
        }
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                content.workflows.get_or_insert_default().project_writes = Some(on);
            });
        });
        crate::step_push::follow_project_writes(cx);
    });
}

// No sink is set while `workflows.project_writes` is off, so a push is refused as off; turning it
// on sets the sink and the push lands, and turning it off again clears it.
#[gpui::test]
async fn step_push_is_refused_while_project_writes_are_off(cx: &mut TestAppContext) {
    set_project_writes(cx, false);
    assert!(cx.update(|cx| queue_push_sink(cx)).is_none());
    let refused =
        cx.update(|cx| bongos_workflow::project_writes::push_queue_item(push_of("sig-a", &[]), cx));
    assert_eq!(refused.await.unwrap_err(), StepPushRefusal::Off);

    set_project_writes(cx, true);
    assert!(cx.update(|cx| queue_push_sink(cx)).is_some());

    set_project_writes(cx, false);
    assert!(cx.update(|cx| queue_push_sink(cx)).is_none());
}
