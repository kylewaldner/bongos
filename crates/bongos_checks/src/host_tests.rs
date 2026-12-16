//! Tests of the `checks` host command: the process that holds the writer runs commands in its
//! engine.

use std::cell::RefCell;

use futures::channel::oneshot;
use gpui::TestAppContext;
use serde_json::json;

use crate::engine::ChecksEvent;
use crate::engine_tests::World;
use crate::host::{CHECKS_NAMESPACE, ChecksCommand, ChecksReply, handle};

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
