//! The host commands of `pool`, `queue` and `trigger`: each command over its real store (a state
//! store in a temporary directory, the broker over real pool stores, the triggers over the fake run
//! engine of the trigger tests), and the registered handlers reached through
//! `EngineAccess::extension`. The clock is the test's; nothing sleeps.

use std::sync::Arc;

use anyhow::Result;
use bongos_engine_host::{EngineAccess, HostCommands};
use bongos_pools_model::scope::ScopeSource;
use bongos_pools_model::{ItemState, PoolKind};
use bongos_project_repo::StateWriter;
use bongos_project_repo::test_support::FakeAuthority;
use bongos_workflow::RunStatus;
use gpui::TestAppContext;
use serde_json::{Value, json};
use settings::Settings as _;
use tempfile::TempDir;

use crate::broker_tests::{POLL, World, ask, lease, need, pool, watch};
use crate::host_commands::{
    POOLS_OFF, POOLS_SCHEMA, PoolCommand, QUEUE_ITEMS_SCHEMA, QueueCommand, TRIGGERS_SCHEMA, by_of,
    list_reply, pool_reply, queue_reply, settle, trigger_reply,
};
use crate::queue_links_tests::{bench, put, source};
use crate::queues_tests::{FIXES, book, fields, items, queues};
use crate::store_test_support::{host, writer};
use crate::trigger_scheduler_tests::{project_with, use_pools_settings};
use crate::triggers_tests::{Bench, base, days, entry, file, hours, minutes, nightly};
use crate::{
    FiringKind, FiringResult, PoolsEvent, PoolsSettings, QUEUES_FILE, Queues, RecordResult,
    ReleaseWhy, TriggersCommand,
};

fn queue_writer(root: &TempDir) -> Arc<StateWriter> {
    writer(&crate::broker_tests::location(root.path(), "p"))
}

fn push(queues: &Queues, text: &str, person: Option<&str>, attest: bool) -> Value {
    queue_reply(
        queues,
        QueueCommand::Push {
            queue: "fixes".to_string(),
            fields: fields(&[("test", text)]),
            unattended: None,
            before: Vec::new(),
            after: Vec::new(),
            areas: Vec::new(),
            paths: Vec::new(),
            person: person.map(str::to_string),
        },
        attest,
    )
    .unwrap()
}

fn list(queues: &Queues, queue: Option<&str>, state: Option<&str>) -> Value {
    queue_reply(
        queues,
        QueueCommand::List {
            queue: queue.map(str::to_string),
            state: state.map(str::to_string),
        },
        false,
    )
    .unwrap()["items"]
        .clone()
}

fn refs(doc: &Value) -> Vec<&str> {
    doc["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item["ref"].as_str().unwrap())
        .collect()
}

// ---- queue ----

// A push answers with its item, and a list in the same writer shows it at once.
#[test]
fn a_pushed_item_is_in_the_next_list() {
    let root = TempDir::new().unwrap();
    let writer = queue_writer(&root);
    let queues = queues("p", &writer, &book("p", FIXES));
    assert_eq!(refs(&list(&queues, None, None)), Vec::<&str>::new());

    let pushed = push(&queues, "cargo test", None, false);
    assert_eq!(pushed["message"], "pushed item fixes#1");
    assert_eq!(pushed["item"]["ref"], "fixes#1");
    push(&queues, "second", None, false);

    let doc = list(&queues, None, None);
    assert_eq!(doc["schema"], QUEUE_ITEMS_SCHEMA);
    assert_eq!(doc["project"], "p");
    assert_eq!(refs(&doc), ["fixes#1", "fixes#2"]);
    assert_eq!(doc["items"][0]["fields"]["test"], "cargo test");
    assert_eq!(doc["items"][0]["state"], "open");
    assert_eq!(refs(&list(&queues, Some("fixes"), Some("open"))).len(), 2);
    assert!(refs(&list(&queues, Some("other"), None)).is_empty());
    assert!(refs(&list(&queues, None, Some("done"))).is_empty());
}

// A push with areas and paths stores both lists on the item.
#[test]
fn a_push_stores_its_areas_and_its_paths() {
    let root = TempDir::new().unwrap();
    let writer = queue_writer(&root);
    let queues = queues("p", &writer, &book("p", FIXES));
    queue_reply(
        &queues,
        QueueCommand::Push {
            queue: "fixes".to_string(),
            fields: fields(&[("test", "x")]),
            unattended: None,
            before: Vec::new(),
            after: Vec::new(),
            areas: vec!["editor".to_string(), "ui".to_string()],
            paths: vec!["crates/foo/**".to_string()],
            person: None,
        },
        false,
    )
    .unwrap();
    let stored = items(&writer);
    assert_eq!(stored[0].areas, ["editor", "ui"]);
    assert_eq!(stored[0].paths, ["crates/foo/**"]);
    assert_eq!(stored[0].scope, Some(ScopeSource::Given));
    assert_eq!(stored[0].scope.as_ref().unwrap().to_string(), "areas given");
    // A push that names neither list notes that none were given.
    push(&queues, "y", None, false);
    let stored = items(&writer);
    assert!(stored[1].areas.is_empty() && stored[1].paths.is_empty());
    assert_eq!(
        stored[1].scope,
        Some(ScopeSource::Unknown {
            why: "none were given".to_string()
        })
    );
    let sent: QueueCommand = serde_json::from_value(json!({
        "verb": "push", "queue": "fixes", "areas": ["a"], "paths": ["p/**"],
    }))
    .unwrap();
    assert!(matches!(
        sent,
        QueueCommand::Push { areas, paths, .. } if areas == ["a"] && paths == ["p/**"]
    ));
}

// `by` is the person's name only from a peer that may speak for one; else `cli`.
#[test]
fn a_person_is_named_only_by_a_peer_that_may_attest_one() {
    assert_eq!(by_of(Some("kim"), true), "kim");
    assert_eq!(by_of(Some("kim"), false), "cli");
    assert_eq!(by_of(None, true), "cli");
    assert_eq!(by_of(Some("  "), true), "cli");

    let root = TempDir::new().unwrap();
    let queues = queues("p", &queue_writer(&root), &book("p", FIXES));
    assert_eq!(
        push(&queues, "a", Some("kim"), true)["item"]["pushed"]["by"],
        "kim"
    );
    assert_eq!(
        push(&queues, "b", Some("kim"), false)["item"]["pushed"]["by"],
        "cli"
    );
    assert_eq!(
        push(&queues, "c", None, true)["item"]["pushed"]["by"],
        "cli"
    );
}

#[test]
fn a_push_the_queue_refuses_writes_nothing() {
    let root = TempDir::new().unwrap();
    let queues = queues("p", &queue_writer(&root), &book("p", FIXES));
    let refused = |queue: &str, pairs: &[(&str, &str)]| {
        queue_reply(
            &queues,
            QueueCommand::Push {
                queue: queue.to_string(),
                fields: fields(pairs),
                unattended: None,
                before: Vec::new(),
                after: Vec::new(),
                areas: Vec::new(),
                paths: Vec::new(),
                person: None,
            },
            false,
        )
        .unwrap_err()
        .to_string()
    };
    assert!(refused("nope", &[("test", "x")]).contains("no queue `nope`"));
    assert!(refused("fixes", &[]).contains("test"));
    assert!(refused("fixes", &[("test", "token=abc")]).contains("secret"));
    assert!(refs(&list(&queues, None, None)).is_empty());
}

/// A push over the host command with `before` and `after`, as the command line sends it.
fn push_linked(queues: &Queues, text: &str, before: &[&str], after: &[&str]) -> Result<Value> {
    queue_reply(
        queues,
        serde_json::from_value(json!({
            "verb": "push", "queue": "fixes", "fields": { "test": text },
            "before": before, "after": after,
        }))
        .unwrap(),
        false,
    )
}

fn ids(links: &[bongos_pools_model::Link]) -> Vec<String> {
    links.iter().map(|link| link.id.clone()).collect()
}

#[gpui::test]
async fn a_push_over_the_host_command_stores_both_link_lists(_cx: &mut TestAppContext) {
    let bench = bench();
    let queues = queues("p", &bench.writer, &book("p", FIXES)).with_links(true);
    push_linked(&queues, "one", &[], &[]).unwrap();
    push_linked(&queues, "two", &[], &[]).unwrap();
    let reply = push_linked(&queues, "three", &["fixes#1"], &["fixes#2"]).unwrap();
    assert_eq!(reply["message"], "pushed item fixes#3");
    let all = items(&bench.writer);
    assert_eq!(ids(&all[2].before), vec![all[0].id.clone()]);
    assert_eq!(ids(&all[2].after), vec![all[1].id.clone()]);
}

#[gpui::test]
async fn a_push_naming_a_task_slug_links_through_the_tasks_source(_cx: &mut TestAppContext) {
    let bench = bench();
    let with = queues("p", &bench.writer, &book("p", FIXES))
        .with_links(true)
        .with_tasks(Some(source()));
    push_linked(&with, "one", &["t1"], &[]).unwrap();
    assert_eq!(ids(&items(&bench.writer)[0].before), vec!["t1".to_string()]);

    let without = queues("p", &bench.writer, &book("p", FIXES)).with_links(true);
    let error = push_linked(&without, "two", &["t1"], &[]).unwrap_err();
    assert!(!error.to_string().is_empty());
    assert_eq!(items(&bench.writer).len(), 1);
}

#[gpui::test]
async fn a_refused_links_reason_is_the_error_text(_cx: &mut TestAppContext) {
    let bench = bench();
    let off = queues("p", &bench.writer, &book("p", FIXES));
    let error = push_linked(&off, "one", &["fixes#9"], &[]).unwrap_err();
    assert_eq!(error.to_string(), "fix links are off (queues.links)");
    let on = queues("p", &bench.writer, &book("p", FIXES)).with_links(true);
    let error = push_linked(&on, "one", &["fixes#9"], &[]).unwrap_err();
    assert!(error.to_string().contains("fixes#9"), "{error}");
    assert!(items(&bench.writer).is_empty());
}

/// Items pushed with links over the graph of `source` (t1 Build, t2 Ship): a free one, one that
/// comes after Build, and one that comes before Ship.
fn linked_fixes(bench: &crate::lanes_tests::LaneBench) {
    let on = queues("p", &bench.writer, &book("p", FIXES))
        .with_links(true)
        .with_tasks(Some(source()));
    push_linked(&on, "free", &[], &[]).unwrap();
    push_linked(&on, "waiting", &[], &["t1"]).unwrap();
    push_linked(&on, "holding", &["t2"], &[]).unwrap();
}

fn list_with(queues: &Queues) -> Value {
    list(queues, None, None)
}

#[gpui::test]
async fn a_list_names_what_a_waiting_fix_waits_on_and_what_a_holding_fix_holds(
    _cx: &mut TestAppContext,
) {
    let bench = bench();
    linked_fixes(&bench);
    let on = queues("p", &bench.writer, &book("p", FIXES))
        .with_links(true)
        .with_tasks(Some(source()));
    let doc = list_with(&on);
    let shown = doc["items"].as_array().unwrap();

    assert_eq!(shown[1]["waits"], json!(["after Build"]));
    assert_eq!(shown[1]["holds"], json!([]));
    let waiting = shown[1]["text"].as_str().unwrap();
    assert!(waiting.starts_with("after Build"), "{waiting}");

    assert_eq!(shown[2]["holds"], json!(["Ship"]));
    assert_eq!(shown[2]["waits"], json!([]));
    let holding = shown[2]["text"].as_str().unwrap();
    assert!(holding.contains("before: Ship (held)"), "{holding}");
    assert_eq!(
        shown[2]["notes"].as_array().unwrap().len(),
        items(&bench.writer)[2].link_notes.len()
    );
    // The stored links are still the item's own lists.
    assert_eq!(shown[2]["before"][0]["id"], "t2");
    assert_eq!(shown[1]["after"][0]["id"], "t1");
}

#[gpui::test]
async fn a_free_item_shows_no_reason(_cx: &mut TestAppContext) {
    let bench = bench();
    linked_fixes(&bench);
    let on = queues("p", &bench.writer, &book("p", FIXES))
        .with_links(true)
        .with_tasks(Some(source()));
    let doc = list_with(&on);
    let free = &doc["items"][0];
    assert_eq!(free["waits"], json!([]));
    assert_eq!(free["holds"], json!([]));
    assert_eq!(free["notes"], json!([]));
    assert_eq!(free["before"], json!([]));
    assert!(free.get("text").is_none());
}

#[gpui::test]
async fn with_links_off_the_list_is_the_plain_document(_cx: &mut TestAppContext) {
    let bench = bench();
    linked_fixes(&bench);
    let off = queues("p", &bench.writer, &book("p", FIXES)).with_tasks(Some(source()));
    let doc = list_with(&off);
    let plain =
        crate::host_commands::queue_items_doc("p", &items(&bench.writer), None, None).unwrap();
    assert_eq!(doc, plain);
    for item in doc["items"].as_array().unwrap() {
        for key in ["waits", "holds", "notes", "text"] {
            assert!(item.get(key).is_none(), "{key} in {item}");
        }
    }
    // Links on but no graph: no reasons either.
    let no_graph = queues("p", &bench.writer, &book("p", FIXES)).with_links(true);
    assert_eq!(list_with(&no_graph), plain);
}

#[gpui::test]
async fn link_names_an_item_or_the_item_a_run_holds(_cx: &mut TestAppContext) {
    use bongos_pools_model::{Claim, ClaimBy};
    let bench = bench();
    let queues = queues("p", &bench.writer, &book("p", FIXES)).with_links(true);
    push_linked(&queues, "one", &[], &[]).unwrap();
    push_linked(&queues, "two", &[], &[]).unwrap();
    let mut claimed = items(&bench.writer)[1].clone();
    claimed.state = ItemState::Claimed;
    claimed.claim = Some(Claim {
        by: ClaimBy::Lane("build-1".to_string()),
        run: "run-7".to_string(),
        since: crate::queues_tests::NOW.to_string(),
    });
    put(&bench.writer, &claimed);
    let link =
        |payload: Value| queue_reply(&queues, serde_json::from_value(payload).unwrap(), false);

    let reply = link(json!({ "verb": "link", "own": "run-7", "before": ["fixes#1"] })).unwrap();
    assert_eq!(reply["message"], "linked item fixes#2");
    let first = items(&bench.writer)[0].id.clone();
    assert_eq!(ids(&items(&bench.writer)[1].before), vec![first]);

    let reply =
        link(json!({ "verb": "link", "reference": "fixes#1", "after": ["fixes#2"] })).unwrap();
    assert_eq!(reply["message"], "linked item fixes#1");
    assert_eq!(reply["item"]["after"][0]["name"], "fixes#2");
    let error = link(json!({ "verb": "link", "own": "run-8", "before": ["fixes#1"] })).unwrap_err();
    assert_eq!(error.to_string(), "no queue item is claimed by run run-8");
    assert!(link(json!({ "verb": "link", "before": ["fixes#1"] })).is_err());
    assert!(
        link(
            json!({ "verb": "link", "reference": "fixes#1", "own": "run-7", "before": ["fixes#2"] })
        )
        .is_err()
    );
}

#[test]
fn an_old_push_payload_has_no_links() {
    let old: QueueCommand =
        serde_json::from_value(json!({ "verb": "push", "queue": "q", "fields": {} })).unwrap();
    assert!(matches!(
        old,
        QueueCommand::Push { before, after, .. } if before.is_empty() && after.is_empty()
    ));
}

#[test]
fn the_payload_the_command_line_sends_is_read() {
    let push: QueueCommand = serde_json::from_value(json!({
        "verb": "push",
        "queue": "fixes",
        "fields": { "test": "x" },
        "unattended": "off",
    }))
    .unwrap();
    assert_eq!(
        push,
        QueueCommand::Push {
            queue: "fixes".to_string(),
            fields: fields(&[("test", "x")]),
            unattended: Some(false),
            before: Vec::new(),
            after: Vec::new(),
            areas: Vec::new(),
            paths: Vec::new(),
            person: None,
        }
    );
    let on: QueueCommand =
        serde_json::from_value(json!({ "verb": "push", "queue": "q", "unattended": "on" }))
            .unwrap();
    assert!(matches!(
        on,
        QueueCommand::Push {
            unattended: Some(true),
            ..
        }
    ));
    let none: QueueCommand =
        serde_json::from_value(json!({ "verb": "push", "queue": "q", "unattended": null }))
            .unwrap();
    assert!(matches!(
        none,
        QueueCommand::Push {
            unattended: None,
            ..
        }
    ));
    assert!(
        serde_json::from_value::<QueueCommand>(
            json!({ "verb": "push", "queue": "q", "unattended": "maybe" })
        )
        .is_err()
    );
    assert_eq!(
        serde_json::from_value::<QueueCommand>(json!({ "verb": "list" })).unwrap(),
        QueueCommand::List {
            queue: None,
            state: None
        }
    );
    assert!(serde_json::from_value::<QueueCommand>(json!({ "verb": "frob" })).is_err());
}

// Under a remote authority the list is the record's items, whatever this process's own store holds.
#[test]
fn a_list_given_a_remote_record_shows_its_items_and_not_the_stores() {
    let root = TempDir::new().unwrap();
    let queues = queues("p", &queue_writer(&root), &book("p", FIXES));
    push(&queues, "local", None, false);
    let mut remote = queues.items("fixes").unwrap().remove(0);
    remote.id = "remote-item".to_string();
    remote.seq = 7;

    let shown = list_reply(
        &queues,
        Some("fixes".to_string()),
        None,
        Some(&[remote.clone()]),
    )
    .unwrap();
    assert_eq!(refs(&shown["items"]), ["fixes#7"]);
    let other = list_reply(&queues, Some("other".to_string()), None, Some(&[remote])).unwrap();
    assert!(refs(&other["items"]).is_empty());
    let own = list_reply(&queues, None, None, None).unwrap();
    assert_eq!(refs(&own["items"]), ["fixes#1"]);
}

// Close and requeue take `<queue>#<seq>` or an item id; a closed item is open again with no
// attempt; a list filters by state.
#[test]
fn close_and_requeue_name_an_item_by_reference_or_id() {
    let root = TempDir::new().unwrap();
    let queues = queues("p", &queue_writer(&root), &book("p", FIXES));
    let first = push(&queues, "a", None, false);
    push(&queues, "b", None, false);
    let id = first["item"]["id"].as_str().unwrap().to_string();

    let close = |item: &str, reason: &str, attest: bool| {
        queue_reply(
            &queues,
            QueueCommand::Close {
                item: item.to_string(),
                reason: reason.to_string(),
                person: Some("kim".to_string()),
            },
            attest,
        )
    };
    let closed = close(&id, "not needed", true).unwrap();
    assert_eq!(closed["message"], "item fixes#1 is closed");
    assert_eq!(closed["item"]["ended"]["by"], "kim");
    assert_eq!(closed["item"]["ended"]["why"], "not needed");
    assert_eq!(refs(&list(&queues, None, Some("closed"))), ["fixes#1"]);
    assert_eq!(refs(&list(&queues, None, Some("open"))), ["fixes#2"]);

    assert!(
        close("fixes#2", "  ", false)
            .unwrap_err()
            .to_string()
            .contains("why")
    );
    assert!(close("fixes#9", "x", false).is_err());
    assert!(close("not an item", "x", false).is_err());
    let by_cli = close("fixes/2", "dup", false).unwrap();
    assert_eq!(by_cli["item"]["ended"]["by"], "cli");

    let requeue = |item: &str| {
        queue_reply(
            &queues,
            QueueCommand::Requeue {
                item: item.to_string(),
                person: None,
            },
            false,
        )
    };
    let reopened = requeue("fixes#1").unwrap();
    assert_eq!(reopened["message"], "item fixes#1 is open again");
    assert_eq!(reopened["item"]["state"], "open");
    assert_eq!(reopened["item"]["attempts"], 0);
    assert!(requeue("fixes#1").is_err(), "an open item is not requeued");
    assert_eq!(refs(&list(&queues, None, Some("open"))), ["fixes#1"]);
    assert!(
        queue_reply(
            &queues,
            QueueCommand::List {
                queue: None,
                state: Some("sleeping".to_string())
            },
            false
        )
        .is_err()
    );
}

// A claimed item is not closed: its run is cancelled first.
#[test]
fn a_claimed_item_is_not_closed() {
    let root = TempDir::new().unwrap();
    let writer = queue_writer(&root);
    let queues = queues("p", &writer, &book("p", FIXES));
    crate::queues_tests::put_item(&writer, 1, &[("test", "a")]);
    writer
        .transact(|tx| {
            let key = bongos_pools_model::item_key("fixes", 1);
            let mut item: bongos_pools_model::Item = tx
                .kv(bongos_pools_model::QUEUES_NAMESPACE)
                .get(&key)?
                .unwrap()
                .try_into()?;
            item.state = ItemState::Claimed;
            item.claim = Some(bongos_pools_model::Claim {
                by: bongos_pools_model::ClaimBy::Lane("build-1".to_string()),
                run: "run-1".to_string(),
                since: crate::queues_tests::NOW.to_string(),
            });
            tx.kv(bongos_pools_model::QUEUES_NAMESPACE)
                .put(&key, toml::Value::try_from(&item)?)
        })
        .unwrap();
    let error = queue_reply(
        &queues,
        QueueCommand::Close {
            item: "fixes#1".to_string(),
            reason: "x".to_string(),
            person: None,
        },
        false,
    )
    .unwrap_err();
    assert!(
        error.to_string().contains("cancel its run first"),
        "{error}"
    );
    assert_eq!(refs(&list(&queues, None, Some("claimed"))), ["fixes#1"]);
}

// ---- trigger ----

fn fire(name: &str, scheduled: bool, person: Option<&str>) -> TriggersCommand {
    TriggersCommand::Fire {
        name: name.to_string(),
        scheduled,
        person: person.map(str::to_string),
        inputs: None,
    }
}

fn send(
    bench: &Bench,
    command: TriggersCommand,
    attest: bool,
    cx: &mut TestAppContext,
) -> anyhow::Result<Value> {
    let answer = cx.update(|cx| trigger_reply(&bench.triggers, command, attest, cx));
    cx.run_until_parked();
    answer
}

#[test]
fn the_payload_the_command_line_sends_to_a_trigger_is_read() {
    assert_eq!(
        serde_json::from_value::<TriggersCommand>(
            json!({ "verb": "fire", "name": "nightly", "scheduled": true })
        )
        .unwrap(),
        fire("nightly", true, None)
    );
    assert_eq!(
        serde_json::from_value::<TriggersCommand>(json!({ "verb": "fire", "name": "n" })).unwrap(),
        fire("n", false, None)
    );
    assert_eq!(
        serde_json::from_value::<TriggersCommand>(json!({ "verb": "list" })).unwrap(),
        TriggersCommand::List
    );
    let record = TriggersCommand::RecordResult(RecordResult {
        name: "n".to_string(),
        run: "r".to_string(),
        result: FiringResult::Skipped { why: "x".into() },
    });
    let sent = serde_json::to_value(&record).unwrap();
    assert_eq!(sent["verb"], "record_result");
    assert_eq!(
        serde_json::from_value::<TriggersCommand>(sent).unwrap(),
        record
    );
}

// A firing by hand names the person only from a peer that may speak for one.
#[gpui::test]
fn a_manual_firing_is_by_the_person_or_by_the_command_line(cx: &mut TestAppContext) {
    let bench = Bench::new("p", &file(&[nightly("")]), cx);
    let fired = send(&bench, fire("nightly", false, Some("kim")), true, cx).unwrap();
    assert_eq!(fired["outcome"], "claimed");
    let run = fired["run"].as_str().unwrap().to_string();
    assert_eq!(bench.last_run("nightly"), run);
    let entry = bench.record("nightly").history.pop().unwrap();
    assert_eq!(
        (entry.firing, entry.by.as_deref()),
        (FiringKind::Manual, Some("kim"))
    );

    // The first run ended: a second firing by a peer that may not speak for a person is by `cli`.
    bench.engine.set(&run, RunStatus::Succeeded);
    let again = send(&bench, fire("nightly", false, Some("kim")), false, cx).unwrap();
    assert_eq!(again["outcome"], "claimed", "{again}");
    let entry = bench.record("nightly").history.pop().unwrap();
    assert_eq!(
        (entry.firing, entry.by.as_deref()),
        (FiringKind::Manual, Some("cli"))
    );
}

#[gpui::test]
fn a_firing_of_an_undeclared_trigger_or_while_drained_is_refused(cx: &mut TestAppContext) {
    let bench = Bench::new("p", &file(&[nightly("")]), cx);
    let error = send(&bench, fire("nope", false, None), false, cx).unwrap_err();
    assert!(error.to_string().contains("no trigger nope"), "{error}");
    bench.triggers.set_drained(true);
    let error = send(&bench, fire("nightly", false, None), false, cx).unwrap_err();
    assert!(
        error.to_string().contains(crate::triggers::DRAINING),
        "{error}"
    );
    assert!(bench.engine.requests().is_empty());
    assert_eq!(bench.record("nightly"), Default::default());
}

// A scheduled firing outside every slot records a note and does nothing; at a slot it fires once,
// and the same slot is not fired again.
#[gpui::test]
fn a_scheduled_firing_fires_only_within_its_slot(cx: &mut TestAppContext) {
    let bench = Bench::new("p", &file(&[nightly("")]), cx);
    bench.at(hours(1));
    let answer = send(&bench, fire("nightly", true, None), false, cx).unwrap();
    assert_eq!(answer["outcome"], "outside_slot");
    assert_eq!(
        answer["message"],
        "nightly: scheduled firing outside its slot; nothing fired"
    );
    assert!(bench.engine.requests().is_empty());
    let record = bench.record("nightly");
    assert_eq!(record.last_slot, None, "no slot was dealt with");
    assert_eq!(record.last_run, None);
    let note = record.history.last().unwrap();
    assert_eq!(note.firing, FiringKind::Missed);
    assert_eq!(note.note.as_deref(), Some(crate::OUTSIDE_SLOT));
    assert_eq!(note.run, None);

    // 31 minutes after the 03:00 slot is outside the tolerance of 30.
    bench.at(hours(3) + minutes(31));
    let late = send(&bench, fire("nightly", true, None), false, cx).unwrap();
    assert_eq!(late["outcome"], "outside_slot");
    assert!(bench.engine.requests().is_empty());

    bench.at(hours(3) + minutes(5));
    let fired = send(&bench, fire("nightly", true, None), false, cx).unwrap();
    assert_eq!(fired["outcome"], "claimed", "{fired}");
    assert_eq!(bench.engine.requests().len(), 1);
    assert_eq!(
        bench.record("nightly").last_slot,
        Some(crate::triggers::stamp(&(base() + hours(3))))
    );

    for _ in 0..2 {
        let duplicate = send(&bench, fire("nightly", true, None), false, cx).unwrap();
        assert_eq!(duplicate["outcome"], "duplicate");
    }
    assert_eq!(bench.engine.requests().len(), 1, "the slot fired once");

    // The next day's slot is a new one.
    bench.at(days(1) + hours(3));
    let next = send(&bench, fire("nightly", true, None), false, cx).unwrap();
    assert!(
        matches!(next["outcome"].as_str(), Some("claimed" | "skipped")),
        "{next}"
    );
}

// A scheduled firing of a trigger with no timer is refused.
#[gpui::test]
fn a_scheduled_firing_needs_a_timer(cx: &mut TestAppContext) {
    let text = file(&[entry(
        "after",
        "{ run_ended = { workflow = \"check\", result = \"failed\" } }",
        "{ workflow = \"fix\" }",
        "",
    )]);
    let bench = Bench::new("p", &text, cx);
    let error = send(&bench, fire("after", true, None), false, cx).unwrap_err();
    assert!(error.to_string().contains("has no timer"), "{error}");
    assert!(bench.record("after").history.is_empty());
    // By hand it fires.
    let fired = send(&bench, fire("after", false, None), false, cx).unwrap();
    assert_eq!(fired["outcome"], "claimed");
}

#[gpui::test]
fn trigger_list_names_the_schema_and_each_trigger(cx: &mut TestAppContext) {
    let text = file(&[
        nightly(""),
        entry(
            "after",
            "{ run_ended = { workflow = \"check\", result = \"failed\" } }",
            "{ workflow = \"fix\" }",
            "",
        ),
    ]);
    let bench = Bench::new("p", &text, cx);
    bench.at(hours(1));
    let listed = send(&bench, TriggersCommand::List, false, cx).unwrap();
    let doc = &listed["triggers"];
    assert_eq!(doc["schema"], TRIGGERS_SCHEMA);
    assert_eq!(doc["project"], "p");
    let triggers = doc["triggers"].as_array().unwrap();
    assert_eq!(triggers.len(), 2);
    assert_eq!(triggers[0]["name"], "nightly");
    assert_eq!(triggers[0]["on"]["kind"], "timer");
    assert_eq!(
        triggers[0]["next_slot"],
        crate::triggers::stamp(&(base() + hours(3)))
    );
    assert_eq!(triggers[0]["last_result"], Value::Null);
    assert_eq!(triggers[1]["on"]["kind"], "run_ended");
    assert_eq!(triggers[1]["next_slot"], Value::Null);

    bench.at(hours(3));
    let fired = send(&bench, fire("nightly", true, None), false, cx).unwrap();
    let run = fired["run"].as_str().unwrap();
    let listed = send(&bench, TriggersCommand::List, false, cx).unwrap();
    let nightly = &listed["triggers"]["triggers"][0];
    assert_eq!(nightly["last_run"], run);
    assert!(
        nightly["last_result"]
            .as_str()
            .unwrap()
            .starts_with("started run"),
        "{nightly}"
    );
    assert_eq!(nightly["history"].as_array().unwrap().len(), 1);
}

#[gpui::test]
fn a_recorded_result_replaces_the_one_a_firing_left(cx: &mut TestAppContext) {
    let bench = Bench::new("p", &file(&[nightly("")]), cx);
    let fired = send(&bench, fire("nightly", false, None), false, cx).unwrap();
    let run = fired["run"].as_str().unwrap().to_string();
    let record = |run: &str| {
        TriggersCommand::RecordResult(RecordResult {
            name: "nightly".to_string(),
            run: run.to_string(),
            result: FiringResult::Failed {
                why: "the lanes did not start".to_string(),
            },
        })
    };
    let answer = send(&bench, record(&run), false, cx).unwrap();
    assert_eq!(answer["recorded"], true);
    assert_eq!(
        bench.record("nightly").last_result,
        Some(FiringResult::Failed {
            why: "the lanes did not start".to_string()
        })
    );
    let none = send(&bench, record("another-run"), false, cx).unwrap();
    assert_eq!(none["recorded"], false);
}

// ---- pool ----

#[gpui::test]
fn pool_status_lists_holds_and_waiters_and_release_frees_the_next(cx: &mut TestAppContext) {
    let world = World::new();
    let a = world.project(
        cx,
        "a",
        host(1),
        vec![pool("db", PoolKind::Mutex, 1)],
        vec![pool("gpu", PoolKind::Slots, 2)],
    );
    let first = watch(cx, a.broker.acquire(ask("job-1", &[need("db")])));
    cx.run_until_parked();
    let held = lease(&first);
    let second = watch(cx, a.broker.acquire(ask("job-2", &[need("db")])));
    cx.run_until_parked();

    let status = |cx: &mut TestAppContext| {
        let task = pool_reply(&a.broker, PoolCommand::Status, false).unwrap();
        cx.run_until_parked();
        cx.foreground_executor().block_on(task).unwrap()["status"].clone()
    };
    let doc = status(cx);
    assert_eq!(doc["schema"], POOLS_SCHEMA);
    assert_eq!(doc["project"], "a");
    let pools = doc["pools"].as_array().unwrap();
    let named = |name: &str| {
        pools
            .iter()
            .find(|pool| pool["name"] == name)
            .unwrap()
            .clone()
    };
    let db = named("db");
    assert_eq!(
        (db["scope"].as_str(), db["kind"].as_str()),
        (Some("project"), Some("mutex"))
    );
    assert_eq!(db["holds"].as_array().unwrap().len(), 1);
    assert_eq!(db["holds"][0]["owner"], "job-1");
    assert_eq!(db["waiters"][0]["position"], 1);
    assert_eq!(db["waiters"][0]["owner"], "job-2");
    assert_eq!(named("gpu")["scope"], "machine");
    let hold = db["holds"][0]["id"].as_str().unwrap().to_string();
    assert!(hold.starts_with("db#"), "{hold}");

    // Releasing by hand frees the next waiter in the same transaction.
    let release = |hold: &str, cx: &mut TestAppContext| {
        let task = pool_reply(
            &a.broker,
            PoolCommand::Release {
                hold: hold.to_string(),
                person: Some("kim".to_string()),
            },
            true,
        )?;
        cx.run_until_parked();
        cx.foreground_executor().block_on(task)
    };
    let answer = release(&hold, cx).unwrap();
    assert_eq!(
        answer["message"],
        format!("released {hold} (it was held by holder job-1)")
    );
    cx.run_until_parked();
    let next = lease(&second);
    let doc = status(cx);
    let db = doc["pools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|pool| pool["name"] == "db")
        .unwrap();
    assert_eq!(db["holds"][0]["owner"], "job-2");
    assert!(db["waiters"].as_array().unwrap().is_empty());
    assert!(a.events.borrow().iter().any(|event| matches!(
        event,
        PoolsEvent::Released { why: ReleaseWhy::ByHand { by }, .. } if by == "kim"
    )));

    // A released hold is not released twice, and the lease that lost it drops quietly.
    assert!(release(&hold, cx).is_err());
    drop(held);
    cx.run_until_parked();
    assert_eq!(
        crate::broker_tests::holds(&crate::broker_tests::read(&a).0, "db"),
        ["job-2"],
        "the lease that lost the hold released nothing of the next one"
    );
    assert!(release("db", cx).is_err());
    assert!(release("db#x", cx).is_err());
    drop(next);
    world.advance(cx, POLL);
}

// ---- the registered handlers ----

#[gpui::test]
async fn the_commands_are_served_under_the_singular_namespaces(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let root = TempDir::new().unwrap();
    let machine = TempDir::new().unwrap();
    let repo = project_with(root.path(), &[(QUEUES_FILE, FIXES)]).await;
    use_pools_settings(cx, machine.path(), &repo);
    let queues = book("p", FIXES);
    cx.update(|cx| {
        crate::host_commands::register(cx);
        cx.set_global(crate::Registration {
            queues: Some(queues.clone()),
            ..Default::default()
        });
        for namespace in ["pool", "queue", "trigger"] {
            assert!(
                HostCommands::handler(namespace, cx).is_some(),
                "{namespace}"
            );
        }
        for namespace in ["pools", "queues", "triggers"] {
            assert!(
                HostCommands::handler(namespace, cx).is_none(),
                "{namespace}"
            );
        }
    });
    let access = EngineAccess::Local(repo.clone());
    let ask = |payload: Value, cx: &mut TestAppContext| {
        cx.update(|cx| access.extension("queue", payload, cx))
    };

    // A push and the list that follows it, in the same writer.
    let pushed = ask(
        json!({ "verb": "push", "queue": "fixes", "fields": { "test": "x" }, "person": "kim" }),
        cx,
    )
    .await
    .unwrap();
    assert_eq!(
        pushed["item"]["pushed"]["by"], "kim",
        "a window may name a person"
    );
    let listed = ask(json!({ "verb": "list" }), cx).await.unwrap();
    assert_eq!(listed["items"]["schema"], QUEUE_ITEMS_SCHEMA);
    assert_eq!(refs(&listed["items"]), ["fixes#1"]);

    let error = ask(json!({ "verb": "frob" }), cx).await.unwrap_err();
    assert!(
        error.to_string().contains("reading the queue command"),
        "{error}"
    );

    // No broker and no triggers run in this process yet: the answer asks the sender to try again.
    let error = cx
        .update(|cx| access.extension("pool", json!({ "verb": "status" }), cx))
        .await
        .unwrap_err();
    assert_eq!(error.to_string(), bongos_engine_host::MOVING_REFUSAL);
    let error = cx
        .update(|cx| access.extension("trigger", json!({ "verb": "list" }), cx))
        .await
        .unwrap_err();
    assert_eq!(error.to_string(), bongos_engine_host::MOVING_REFUSAL);

    // Until the writer's start reads its queues in, a push is asked again, not refused as naming
    // an undeclared queue, and nothing is written.
    queues.forget("p");
    let error = ask(
        json!({ "verb": "push", "queue": "fixes", "fields": { "test": "early" } }),
        cx,
    )
    .await
    .unwrap_err();
    assert_eq!(error.to_string(), bongos_engine_host::MOVING_REFUSAL);
    queues.set_text("p", FIXES);
    let listed = ask(json!({ "verb": "list" }), cx).await.unwrap();
    assert_eq!(refs(&listed["items"]), ["fixes#1"]);

    // With pools off every namespace refuses and nothing is written.
    cx.update(|cx| {
        let mut off = PoolsSettings::get_global(cx).clone();
        off.enabled = false;
        PoolsSettings::override_global(off, cx);
    });
    for (namespace, payload) in [
        ("pool", json!({ "verb": "status" })),
        (
            "queue",
            json!({ "verb": "push", "queue": "fixes", "fields": { "test": "y" } }),
        ),
        ("trigger", json!({ "verb": "list" })),
    ] {
        let error = cx
            .update(|cx| access.extension(namespace, payload, cx))
            .await
            .unwrap_err();
        assert_eq!(error.to_string(), POOLS_OFF, "{namespace}");
    }
    let writer = repo
        .state()
        .and_then(|state| state.writer())
        .unwrap()
        .clone();
    let items: Vec<_> = writer
        .read(|read| crate::queues::read_all_items(&read.kv(bongos_pools_model::QUEUES_NAMESPACE)))
        .unwrap();
    assert_eq!(items.len(), 1, "a refused push writes nothing");
}

const CHECKED_PROJECT: &str = r#"
[[landing.checks]]
name = "unit"
run = { check = { name = "unit", run = "unit.sh", key_inputs = ["Cargo.lock", "app/a.toml"] } }
"#;

// The app's queues of a project (those the flaky sightings are filed through) read its check
// declarations from the definitions its pools run from, fresh on each read, with the fix scope on
// by default: a sighting's check gives its key inputs as paths.
#[gpui::test]
async fn the_app_queues_read_check_inputs_from_the_pools_definitions(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let root = TempDir::new().unwrap();
    let machine = TempDir::new().unwrap();
    let repo = project_with(root.path(), &[(QUEUES_FILE, FIXES)]).await;
    use_pools_settings(cx, machine.path(), &repo);
    let world = World::new();
    let project = world.project(cx, "p", host(1), vec![], vec![]);
    let definitions = TempDir::new().unwrap();
    let project_file = definitions
        .path()
        .join(bongos_project_repo_model::layout::PROJECT_FILE);
    std::fs::write(&project_file, CHECKED_PROJECT).unwrap();
    project
        .broker
        .set_definitions(Some(definitions.path().to_path_buf()), None);
    let checks = crate::PoolsForChecks::new();
    checks.insert(project.broker);
    cx.update(|cx| {
        crate::QueuesSettings::register(cx);
        cx.set_global(crate::Registration {
            queues: Some(book("p", FIXES)),
            checks: Some(checks.clone()),
            ..Default::default()
        });
    });

    let queues = cx
        .update(|cx| crate::host_commands::queues_of("p", cx))
        .expect("the project's queues");
    assert!(queues.fix_scope_on(), "queues.fix_scope is on by default");
    let facts = queues.scope_facts();
    let unit = facts.check("unit").expect("the declared check");
    assert_eq!(unit.paths, ["Cargo.lock", "app/a.toml"]);
    assert!(facts.check("lint").is_none());

    // The file is read on each call: a check declared since is known to the same queues.
    std::fs::write(
        &project_file,
        CHECKED_PROJECT.replace("\"unit\"", "\"lint\""),
    )
    .unwrap();
    assert_eq!(
        facts.check("lint").expect("the check declared since").paths,
        ["Cargo.lock", "app/a.toml"]
    );

    // A project whose pools are not open has no check declarations.
    checks.remove("p");
    let queues = cx
        .update(|cx| crate::host_commands::queues_of("p", cx))
        .unwrap();
    assert!(queues.scope_facts().check("lint").is_none());
}

fn healing_of(
    count: u32,
    depth: u32,
    subject: Option<&str>,
    person: Option<&str>,
) -> bongos_pools_model::Healing {
    use bongos_pools_model::{Healing, StopEntry};
    Healing {
        stops: (0..count)
            .map(|n| StopEntry {
                run: format!("run-{n}"),
                task: "build".to_string(),
                at: crate::queues_tests::NOW.to_string(),
                evidence: Some("tests red".to_string()),
            })
            .collect(),
        count,
        depth,
        subject: subject.map(str::to_string),
        person: person.map(str::to_string),
        heals: 1,
        ..Healing::default()
    }
}

#[gpui::test]
async fn a_list_shows_the_healing_of_an_item(_cx: &mut TestAppContext) {
    let bench = bench();
    let on = queues("p", &bench.writer, &book("p", FIXES));
    for text in ["plain", "folded", "repair", "person"] {
        push_linked(&on, text, &[], &[]).unwrap();
    }
    let mut all = items(&bench.writer);
    all[1].healing = Some(healing_of(3, 1, None, None));
    all[2].healing = Some(healing_of(1, 2, Some("fixes#2"), None));
    all[3].healing = Some(healing_of(0, 1, None, Some("the branch is protected")));
    let doc = crate::host_commands::queue_items_doc("p", &all, None, None).unwrap();
    let shown = doc["items"].as_array().unwrap();
    assert!(shown[0].get("healing").is_none());
    assert!(shown[0].get("text").is_none());
    assert_eq!(shown[1]["healing"]["count"], 3);
    assert_eq!(shown[1]["healing"]["stops"].as_array().unwrap().len(), 3);
    assert_eq!(shown[1]["healing"]["depth"], 1);
    assert_eq!(shown[1]["healing"]["heals"], 1);
    assert_eq!(shown[1]["text"], "run run-2, tests red, 3 stops");
    assert_eq!(shown[2]["healing"]["subject"], "fixes#2");
    assert_eq!(
        shown[2]["text"],
        "run run-0, tests red, 1 stop; repair of fixes#2"
    );
    assert_eq!(shown[3]["healing"]["person"], "the branch is protected");
    assert_eq!(
        shown[3]["text"],
        "a person must act: the branch is protected"
    );
}

/// An authority system that logs the order of `refresh` and `settled`.
fn ordered(refresh_fails: bool) -> (Arc<FakeAuthority>, Arc<std::sync::Mutex<Vec<&'static str>>>) {
    let log = Arc::new(std::sync::Mutex::new(Vec::new()));
    let system = Arc::new(
        FakeAuthority::new(bongos_project_repo::LocalAuthority::new(
            bongos_project_repo_model::authority::EngineId::new("laptop").unwrap(),
            Default::default(),
        ))
        .sentence("an ordered system in a test")
        .provenance(bongos_project_repo_model::authority::Provenance::Cache { at: None })
        .approvals_here(true)
        .call_log(log.clone())
        .refresh_fails(refresh_fails),
    );
    (system, log)
}

#[gpui::test]
async fn settle_refreshes_before_it_waits_for_the_adoption(_cx: &mut TestAppContext) {
    let (system, log) = ordered(false);
    settle(Some(system)).await.unwrap();
    assert_eq!(*log.lock().unwrap(), ["refresh", "settled"]);
}

#[gpui::test]
async fn a_failed_refresh_is_returned_and_nothing_waits_after_it(_cx: &mut TestAppContext) {
    let (system, log) = ordered(true);
    let error = settle(Some(system)).await.unwrap_err();
    assert!(format!("{error:#}").contains("the remote is unreachable"));
    assert_eq!(*log.lock().unwrap(), ["refresh"]);
}

#[gpui::test]
async fn settle_without_an_authority_is_ok_at_once(_cx: &mut TestAppContext) {
    settle(None).await.unwrap();
}

/// 2027-01-01 14:20:00 UTC.
const RETRY_NEXT_AT: u64 = 1_798_813_200;

/// An exhausted item with a scheduled next retry, and an open root that runs on a release.
fn retrying_items(bench: &crate::lanes_tests::LaneBench) -> Vec<bongos_pools_model::Item> {
    use bongos_pools_model::retry::{ExhaustReason, Retry, Under};
    let on = queues("p", &bench.writer, &book("p", FIXES));
    for text in ["plain", "waiting", "root"] {
        push_linked(&on, text, &[], &[]).unwrap();
    }
    let mut all = items(&bench.writer);
    all[1].state = ItemState::Exhausted;
    all[1].healing = Some(bongos_pools_model::Healing {
        retry: Some(Retry {
            reason: ExhaustReason::Environment,
            under: Some(Under {
                release: Some("0.42.1".to_string()),
                commit: None,
                tree: None,
            }),
            rounds: 1,
            next_at: Some(RETRY_NEXT_AT),
            ..Retry::default()
        }),
        ..Default::default()
    });
    all[2].healing = Some(bongos_pools_model::Healing {
        retry: Some(Retry {
            round_release: Some("0.43.0".to_string()),
            ..Retry::default()
        }),
        ..Default::default()
    });
    all
}

fn doc_with_retry(all: &[bongos_pools_model::Item], rounds: Option<u32>) -> Value {
    crate::host_commands::queue_items_doc_with("p", all, None, None, None, &chrono::Utc, rounds)
        .unwrap()
}

#[gpui::test]
async fn a_list_shows_the_wait_next_retry_and_exhausted_under_text(_cx: &mut TestAppContext) {
    let bench = bench();
    let all = retrying_items(&bench);
    let expected = all[1].retry_text(&chrono::Utc, 4).unwrap();
    assert!(
        expected.contains("exhausted under release 0.42.1"),
        "{expected}"
    );
    assert!(expected.contains("next retry at"), "{expected}");
    assert!(expected.contains("round 2 of 4"), "{expected}");
    let doc = doc_with_retry(&all, Some(4));
    let shown = doc["items"].as_array().unwrap();
    assert_eq!(shown[1]["text"], json!(expected));
    assert_eq!(shown[1]["healing"]["retry_text"], json!(expected));
    assert!(shown[0].get("text").is_none());
}

#[gpui::test]
async fn a_list_shows_the_release_an_open_root_runs_on(_cx: &mut TestAppContext) {
    let bench = bench();
    let all = retrying_items(&bench);
    let doc = doc_with_retry(&all, Some(4));
    assert_eq!(doc["items"][2]["text"], "runs on release 0.43.0 or newer");
}

#[gpui::test]
async fn an_old_reader_parses_a_list_with_retry_text(_cx: &mut TestAppContext) {
    #[derive(serde::Deserialize)]
    struct OldItem {
        seq: u64,
        text: Option<String>,
        healing: Option<OldHealing>,
    }
    #[derive(serde::Deserialize)]
    struct OldHealing {
        count: u32,
    }
    #[derive(serde::Deserialize)]
    struct OldDoc {
        schema: String,
        items: Vec<OldItem>,
    }
    let bench = bench();
    let all = retrying_items(&bench);
    let doc = doc_with_retry(&all, Some(4));
    let old: OldDoc = serde_json::from_value(doc.clone()).unwrap();
    assert_eq!(old.schema, QUEUE_ITEMS_SCHEMA);
    assert_eq!(old.items.len(), 3);
    assert_eq!(old.items[1].seq, all[1].seq);
    assert!(old.items[1].text.is_some());
    assert_eq!(old.items[1].healing.as_ref().unwrap().count, 0);
    // The current reader still reads every item of it.
    let read: Vec<bongos_pools_model::Item> = serde_json::from_value(doc["items"].clone()).unwrap();
    assert_eq!(read, all);
}

#[gpui::test]
async fn an_item_with_no_retry_shows_today_s_text_byte_for_byte(_cx: &mut TestAppContext) {
    let bench = bench();
    let mut all = retrying_items(&bench);
    all[0].healing = Some(healing_of(3, 1, None, None));
    // Retries off, or a record with no retry state: the document is the one without retry text.
    let before = doc_with_retry(&all, None);
    assert_eq!(
        doc_with_retry(&all, Some(4))["items"][0],
        before["items"][0]
    );
    assert_eq!(before["items"][0]["text"], "run run-2, tests red, 3 stops");
    assert!(before["items"][0]["healing"].get("retry_text").is_none());
    assert!(before["items"][1].get("text").is_none());
    assert!(before["items"][1]["healing"].get("retry_text").is_none());
    let plain = crate::host_commands::queue_items_doc("p", &all, None, None).unwrap();
    assert_eq!(plain, before);
}
