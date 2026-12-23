//! Tests of the `checks` host command: the process that holds the writer runs commands in its
//! engine.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::Rc;
use std::sync::Arc;

use bongos_checks_model::flaky::signature;
use bongos_project_repo_model::DefinitionTree;
use futures::channel::oneshot;
use gpui::{App, BorrowAppContext as _, Task, TestAppContext};
use serde_json::json;
use settings::SettingsStore;

use crate::engine::ChecksEvent;
use crate::engine_tests::World;
use crate::flaky_seams::{FlakyItemState, FlakyQueue, FlakyQueueRegistry, ItemRef, Sighting};
use crate::flaky_state::{HistoryRow, put_history};
use crate::host::{CHECKS_NAMESPACE, ChecksCommand, ChecksReply, FLAKY_OFF, handle};
use crate::pin::master_definitions;
use crate::test_support::{commit_everything, main_commit};

#[gpui::test]
async fn checks_the_host_command_runs_checks_in_the_writers_engine(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let world = World::new(cx, true);
    assert_eq!(CHECKS_NAMESPACE, "checks");
    let (finished, finishing) = oneshot::channel();
    let finished = RefCell::new(Some(finished));
    cx.update(|cx| {
        cx.subscribe(&world.engine, move |_, event: &ChecksEvent, _| {
            if matches!(event, ChecksEvent::Finished { .. })
                && let Some(finished) = finished.borrow_mut().take()
            {
                finished.send(()).ok();
            }
        })
        .detach()
    });
    let command = ChecksCommand::RunChecks {
        task_id: "l1".to_string(),
        checks: Some(vec!["docs".to_string()]),
        clean: false,
    };
    let payload = serde_json::to_value(&command).unwrap();

    // The second request reaches the engine while the first run is live.
    let (first, second) = cx.update(|cx| {
        (
            handle(payload.clone(), true, cx),
            handle(payload.clone(), false, cx),
        )
    });
    let first = ChecksReply::from_value(first.await.unwrap()).unwrap();
    let second = ChecksReply::from_value(second.await.unwrap()).unwrap();

    assert_eq!(first, ChecksReply::Started);
    assert_eq!(
        second,
        ChecksReply::Refused {
            reason: "Backfill already has checks running".to_string()
        }
    );
    finishing.await.unwrap();
    assert_eq!(world.lines("order"), ["docs"]);
    let records = world.records("docs");
    assert_eq!(records.len(), 1);
    assert!(records[0].verdict.is_pass());

    let ask = |command: ChecksCommand, cx: &mut TestAppContext| {
        cx.update(|cx| handle(serde_json::to_value(&command).unwrap(), true, cx))
    };
    let cancel = ask(
        ChecksCommand::CancelChecks {
            task_id: "nobody".to_string(),
        },
        cx,
    );
    assert_eq!(
        ChecksReply::from_value(cancel.await.unwrap()).unwrap(),
        ChecksReply::Cancelled { stopped: false }
    );
    // No done decider exists yet: no task is held.
    let hold = ask(
        ChecksCommand::WouldHold {
            task_id: "l1".to_string(),
        },
        cx,
    );
    assert_eq!(
        ChecksReply::from_value(hold.await.unwrap()).unwrap(),
        ChecksReply::Hold { reason: None }
    );
    let wrong = cx.update(|cx| handle(json!({ "command": "explode" }), true, cx));
    assert!(wrong.await.is_err());
}

const REGISTRY: &str = "version = 1

[registry]
queue = \"fixes\"

[[test]]
check = \"unit\"
key = \"b::second\"

[[test]]
check = \"unit\"
key = \"a::first\"
group = \"timing\"
first_seen = \"stamp-1\"
item = \"fixes#7\"
";

/// A fix queue that knows its items by id.
struct Items(BTreeMap<String, FlakyItemState>);

impl FlakyQueue for Items {
    fn file(&self, _: &str, _: &Sighting) -> Task<Result<ItemRef, String>> {
        Task::ready(Err("not used".to_string()))
    }
    fn item(&self, queue: &str, id: &str) -> Task<Result<ItemRef, String>> {
        Task::ready(match self.0.get(id) {
            Some(state) => Ok(ItemRef {
                queue: queue.to_string(),
                id: id.to_string(),
                state: *state,
                attempts: 0,
                sightings: 1,
            }),
            None => Err("no such item".to_string()),
        })
    }
    fn reopen_counted(&self, _: &str, _: &str, _: &str) -> Task<Result<ItemRef, String>> {
        Task::ready(Err("not used".to_string()))
    }
    fn close(&self, _: &str, _: &str, _: &str) -> Task<Result<ItemRef, String>> {
        Task::ready(Err("not used".to_string()))
    }
    fn note(&self, _: &str, _: &str, _: &str) -> Task<Result<ItemRef, String>> {
        Task::ready(Err("not used".to_string()))
    }
    fn done_items(&self, _: &str) -> Task<Result<Vec<(ItemRef, String)>, String>> {
        Task::ready(Ok(Vec::new()))
    }
    fn changed(&self, _: Box<dyn Fn(&mut App)>) {}
}

/// A world whose master holds [`REGISTRY`], with one item and a history for `a::first`.
fn flaky_world(cx: &mut TestAppContext, registry_on: bool) -> World {
    let world = World::new(cx, false);
    let repository = world.repo.location().repository.clone();
    std::fs::write(repository.join("definitions/checks/flaky.toml"), REGISTRY).unwrap();
    commit_everything(&repository, "add the flaky registry");
    // The verified commit is the one listed; what master holds after it is not.
    let commit = main_commit(&world.repo);
    let definitions =
        Arc::new(DefinitionTree::parse_dir(&master_definitions(&world.repo)).expect("they parse"));
    world
        .writer()
        .transact(|tx| tx.set_verified_commit(&commit, definitions.clone()))
        .unwrap();
    std::fs::write(
        repository.join("definitions/checks/flaky.toml"),
        format!("{REGISTRY}\n[[test]]\ncheck = \"unit\"\nkey = \"c::unverified\"\n"),
    )
    .unwrap();
    commit_everything(&repository, "add an unverified entry");
    let mut outcomes = vec![false; 16];
    outcomes.extend([true; 4]);
    world
        .writer()
        .transact(|tx| put_history(tx, &signature("unit", "a::first"), &HistoryRow { outcomes }))
        .unwrap();
    cx.update(|cx| {
        FlakyQueueRegistry::set(
            Rc::new(Items(BTreeMap::from([(
                "fixes#7".to_string(),
                FlakyItemState::Claimed,
            )]))),
            cx,
        );
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                let checks = content.task_checks.get_or_insert_default();
                checks.flaky_registry = Some(registry_on);
            });
        });
    });
    world
}

async fn flaky(cx: &mut TestAppContext, json: bool) -> String {
    let answer = cx
        .update(|cx| handle(json!({ "verb": "flaky", "json": json }), true, cx))
        .await
        .unwrap();
    answer["message"].as_str().unwrap().to_string()
}

#[gpui::test]
async fn checks_flaky_lists_the_registry_as_text(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let _world = flaky_world(cx, true);

    let text = flaky(cx, false).await;

    assert_eq!(
        text,
        "check\tkey\tgroup\tfirst seen\trecent\titem\tstate\n\
         unit\ta::first\ttiming\tstamp-1\t4 of 20\tfixes#7\tclaimed\n\
         unit\tb::second\t-\t-\t0 of 0\t-\t-"
    );
}

#[gpui::test]
async fn checks_flaky_lists_the_registry_as_json(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let _world = flaky_world(cx, true);

    let document: serde_json::Value = serde_json::from_str(&flaky(cx, true).await).unwrap();

    assert_eq!(document["schema"], "flaky-tests 1");
    let rows = document["rows"].as_array().unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0]["key"], "a::first");
    assert_eq!(rows[0]["flaked"], 4);
    assert_eq!(rows[0]["runs"], 20);
    assert_eq!(rows[0]["item"], "fixes#7");
    assert_eq!(rows[0]["state"], "claimed");
    assert_eq!(rows[1]["key"], "b::second");
    assert!(rows[1]["state"].is_null());
}

#[gpui::test]
async fn checks_flaky_says_it_is_off_while_the_setting_is_off(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let _world = flaky_world(cx, false);

    assert_eq!(flaky(cx, false).await, FLAKY_OFF);
    assert_eq!(flaky(cx, true).await, FLAKY_OFF);
}

#[gpui::test]
async fn checks_flaky_lists_the_same_rows_in_a_window_that_only_reads_the_state(
    cx: &mut TestAppContext,
) {
    cx.executor().allow_parking();
    let world = flaky_world(cx, true);
    let before = flaky(cx, false).await;
    // The writer let go: this window has no writer to read the histories through.
    world.writer().release();
    assert!(world.repo.state().unwrap().writer().is_none());

    assert_eq!(flaky(cx, false).await, before);
    assert!(before.contains("4 of 20"), "{before}");
}
