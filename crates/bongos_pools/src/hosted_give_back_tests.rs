//! The queue-item give-back of the hosted dispatcher pass, over one in-memory remote.

use std::collections::BTreeMap;
use std::sync::Arc;

use bongos_hosted::health::WriteError;
use bongos_hosted_model::SelfHealing;
use bongos_hosted_model::parts::{Gate, Gated};
use bongos_pools_model::{ClaimBy, ItemState};
use bongos_project_repo_model::authority::RetryPolicy;

use crate::hosted_pass::{ItemGiveBack, ItemGiveBackRequest, gated_item_give_back};
use crate::hosted_pass_tests::fix_queue_pass::set_pools;
use crate::remote_queues::{QueueRecord, RemoteQueueStore, queue_key};
use crate::remote_test_support::{Clock, FakeRemote, InstantWaiter, engine};

const QUEUE: &str = "fixes";
const HOLDER: &str = "hosted-build-1";
const RUN: &str = "6502";

/// The queue's record on the remote, if it has one.
fn record(remote: &FakeRemote) -> Option<QueueRecord> {
    remote
        .body(&queue_key(QUEUE).unwrap())
        .map(|body| toml::from_str(&body).unwrap())
}

/// Item 1 of the queue, taken by the hosted engine [`HOLDER`] in run `run`, no try used yet.
fn taken_by_hosted(remote: &Arc<FakeRemote>, run: &str) {
    let clock = Clock::new();
    let hosted = RemoteQueueStore::new(
        engine(HOLDER),
        remote.clone(),
        Arc::new(move || clock.seconds()),
        RetryPolicy::default(),
        Arc::new(InstantWaiter),
        600,
    );
    smol::block_on(async {
        hosted
            .enqueue(
                QUEUE,
                "id-1",
                BTreeMap::from([("title".to_string(), "one".to_string())]),
                "kim",
            )
            .await
            .unwrap();
        hosted
            .take(QUEUE, ClaimBy::Lane("build-1".to_string()), run)
            .await
            .unwrap()
            .unwrap();
    });
    let mut changed = record(remote).unwrap();
    changed.items[0].run = Some(bongos_hosted_model::note::HostedRun {
        run_id: run.to_string(),
        attempt: 1,
        url: format!("https://example.invalid/runs/{run}"),
    });
    remote.put(
        queue_key(QUEUE).unwrap(),
        &toml::to_string(&changed).unwrap(),
    );
}

/// The gated give-back of the pass over `remote`, with no queues file.
fn gated(remote: &Arc<FakeRemote>, cx: &mut gpui::TestAppContext) -> Gated<Box<dyn ItemGiveBack>> {
    let request = ItemGiveBackRequest {
        project: "p".to_string(),
        engine: engine("dispatcher"),
        state: remote.clone(),
        retry: RetryPolicy::default(),
        self_healing: SelfHealing::default(),
        queues_text: String::new(),
    };
    cx.update(|cx| gated_item_give_back(request, cx))
}

// With `pools.enabled` off (or the pools settings not registered) the health step has no queue to
// write, so a lost run's item stays claimed.
#[gpui::test]
fn with_pools_off_the_pass_gives_back_no_item(cx: &mut gpui::TestAppContext) {
    let remote = Arc::new(FakeRemote::default());
    taken_by_hosted(&remote, RUN);
    let before = record(&remote).unwrap();
    let (reads, swaps) = (remote.reads(), remote.swaps());

    let unregistered = gated(&remote, cx);
    assert_eq!(unregistered.gate(), Some(Gate::PoolsOff));

    set_pools(cx, false);
    let off = gated(&remote, cx);
    assert_eq!(off.gate(), Some(Gate::PoolsOff));
    assert!(off.on().is_none(), "no give-back");
    assert_eq!((remote.reads(), remote.swaps()), (reads, swaps));
    assert_eq!(record(&remote).unwrap(), before);
}

// With pools on the item of a lost run is open again, one try used, in one swap.
#[gpui::test]
fn with_pools_on_a_lost_runs_item_is_given_back_with_one_try_used(cx: &mut gpui::TestAppContext) {
    set_pools(cx, true);
    let remote = Arc::new(FakeRemote::default());
    taken_by_hosted(&remote, RUN);
    let swaps = remote.swaps();
    let mut give_back = gated(&remote, cx).on().expect("the give-back is on");

    assert_eq!(
        give_back.give_back(QUEUE, 1, HOLDER, RUN, "runner-lost"),
        Ok(true)
    );

    assert_eq!(remote.swaps(), swaps + 1, "one swap");
    let remote_item = &record(&remote).unwrap().items[0];
    assert_eq!(
        (remote_item.holder.as_ref(), remote_item.run.as_ref()),
        (None, None)
    );
    let item = &remote_item.item;
    assert_eq!((item.state, item.attempts), (ItemState::Open, 1));
    assert_eq!(item.failures.len(), 1);
    assert_eq!(item.failures[0].run, RUN);
    assert!(item.failures[0].reason.contains("runner-lost"));
}

// An item that is no longer claimed under the lost run (another run took it, or another holder
// holds it) is left as it is.
#[gpui::test]
fn with_pools_on_an_item_no_longer_held_by_the_run_is_left(cx: &mut gpui::TestAppContext) {
    set_pools(cx, true);
    let remote = Arc::new(FakeRemote::default());
    taken_by_hosted(&remote, "7000");
    let before = record(&remote).unwrap();
    let swaps = remote.swaps();
    let mut give_back = gated(&remote, cx).on().expect("the give-back is on");

    assert_eq!(
        give_back.give_back(QUEUE, 1, HOLDER, RUN, "runner-lost"),
        Ok(false)
    );
    assert_eq!(
        give_back.give_back(QUEUE, 1, "hosted-build-2", "7000", "runner-lost"),
        Ok(false)
    );

    assert_eq!(record(&remote).unwrap(), before, "nothing changed");
    assert_eq!(remote.swaps(), swaps, "nothing written");
}

// With no fix queue on the remote there is no item to give back, and nothing is written.
#[gpui::test]
fn with_no_fix_queue_the_give_back_gives_back_no_item(cx: &mut gpui::TestAppContext) {
    set_pools(cx, true);
    let remote = Arc::new(FakeRemote::default());
    let mut give_back = gated(&remote, cx).on().expect("the give-back is on");

    assert_eq!(
        give_back.give_back(QUEUE, 1, HOLDER, RUN, "runner-lost"),
        Ok(false)
    );

    assert_eq!(remote.swaps(), 0);
    assert!(record(&remote).is_none());
}

// A remote that cannot be reached is a remote write error, and the item stays claimed.
#[gpui::test]
fn with_pools_on_a_remote_error_is_a_remote_write_error(cx: &mut gpui::TestAppContext) {
    set_pools(cx, true);
    let remote = Arc::new(FakeRemote::default());
    taken_by_hosted(&remote, RUN);
    let before = record(&remote).unwrap();
    let mut give_back = gated(&remote, cx).on().expect("the give-back is on");
    remote.set_unreachable(true);

    let error = give_back
        .give_back(QUEUE, 1, HOLDER, RUN, "runner-lost")
        .unwrap_err();

    remote.set_unreachable(false);
    assert!(
        matches!(&error, WriteError::Remote(reason) if reason.contains("the remote did not answer")),
        "{error:?}"
    );
    assert_eq!(record(&remote).unwrap(), before);
}
