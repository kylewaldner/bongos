use std::collections::BTreeMap;
use std::sync::Arc;

use bongos_hosted_model::{DefinitionsAt, SelfHealing};
use bongos_pools_model::{
    AttemptFacts, ClaimBy, DIAGNOSIS_DEFINITIONS, ExhaustReason, Healing, Item, ItemState, Link,
    LinkKind, QueueDecl, Retried, Retry, Stamp, Target, Under,
};
use bongos_project_repo_model::authority::{RecordKey, RetryPolicy};
use bongos_workflow_model::FailureReason;
use chrono::Utc;
use gpui::TestAppContext;

use crate::hosted_retries::{may_take, sweep};
use crate::remote_queues::{QueueRecord, RemoteItem, RemoteQueueStore, queue_key};
use crate::remote_test_support::{Clock, FakeRemote, InstantWaiter, engine};

const QUEUE: &str = "fixes";
const OLD: &str = "0.43.0";
const NEW: &str = "0.44.0";
const COMMIT: &str = "c0ffee0123456789";
const TREE: &str = "7ee7ee0123456789";
const AT: &str = "2027-01-01T00:00:00Z";
/// The time the sweeps run at, in Unix seconds.
const NOW: u64 = 1_800_000_000;
/// The next scheduled round the last round wrote on the root.
const NEXT_AT: u64 = NOW + 3_600;
const TASK: &str = "build-api";

fn definitions() -> DefinitionsAt {
    DefinitionsAt {
        commit: COMMIT.to_string(),
        tree: TREE.to_string(),
    }
}

fn under(release: &str) -> Under {
    Under {
        release: Some(release.to_string()),
        commit: Some(COMMIT.to_string()),
        tree: Some(TREE.to_string()),
    }
}

/// Self-healing on in [`QUEUE`] with retries, a new release starting rounds, and two change
/// rounds.
fn settings() -> SelfHealing {
    SelfHealing {
        change_rounds: 2,
        ..SelfHealing::on_for_tests(QUEUE).with_retries()
    }
}

fn dispatcher(remote: &Arc<FakeRemote>, name: &str) -> RemoteQueueStore {
    let clock = Clock::new();
    RemoteQueueStore::new(
        engine(name),
        remote.clone(),
        Arc::new(move || clock.seconds()),
        RetryPolicy::default(),
        Arc::new(InstantWaiter),
        600,
    )
}

fn item(id: &str, seq: u64, state: ItemState, healing: Healing) -> Item {
    Item {
        scope: None,
        id: id.to_string(),
        queue: QUEUE.to_string(),
        seq,
        fields: BTreeMap::from([("title".to_string(), id.to_string())]),
        state,
        attempts: 3,
        claim: None,
        failures: Vec::new(),
        pushed: Stamp {
            by: "self-healing".to_string(),
            at: AT.to_string(),
        },
        ended: None,
        unattended: None,
        refused: None,
        before: vec![Link {
            kind: LinkKind::Task,
            id: TASK.to_string(),
            name: TASK.to_string(),
            started: true,
            stopped: true,
            added: Stamp {
                by: "self-healing".to_string(),
                at: AT.to_string(),
            },
        }],
        after: Vec::new(),
        link_notes: Vec::new(),
        healing: Some(healing),
        areas: Vec::new(),
        paths: Vec::new(),
    }
}

/// An exhausted root `root` with the retry record `retry`, and its exhausted repair `repair`.
fn chain(retry: Retry) -> QueueRecord {
    let root = item(
        "root",
        1,
        ItemState::Exhausted,
        Healing {
            depth: 1,
            environment_count: 2,
            retry: Some(retry),
            ..Healing::default()
        },
    );
    let repair = item(
        "repair",
        2,
        ItemState::Exhausted,
        Healing {
            depth: 2,
            subject: Some("root".to_string()),
            ..Healing::default()
        },
    );
    QueueRecord {
        sequence: 2,
        items: [root, repair]
            .into_iter()
            .map(|item| RemoteItem {
                holder: None,
                run: None,
                item,
            })
            .collect(),
        needs_you: Vec::new(),
    }
}

/// A retry record of a root exhausted under `under`, with the schedule its last round wrote.
fn exhausted_under(under: Option<Under>) -> Retry {
    Retry {
        under,
        rounds: 1,
        next_at: Some(NEXT_AT),
        spent: true,
        ..Retry::default()
    }
}

/// The remote with `record` as the fix queue, and a task held by the chain.
fn remote_with(record: &QueueRecord) -> Arc<FakeRemote> {
    let remote = Arc::new(FakeRemote::default());
    remote.put(queue_key(QUEUE).unwrap(), &toml::to_string(record).unwrap());
    remote.put(task_key(), "held_by = \"root\"\n");
    remote
}

fn task_key() -> RecordKey {
    RecordKey::Task(TASK.to_string())
}

fn record(remote: &FakeRemote) -> QueueRecord {
    toml::from_str(&remote.body(&queue_key(QUEUE).unwrap()).unwrap()).unwrap()
}

fn found(record: &QueueRecord, id: &str) -> Item {
    record
        .items
        .iter()
        .find(|remote| remote.item.id == id)
        .unwrap()
        .item
        .clone()
}

fn retry_of(record: &QueueRecord) -> Retry {
    found(record, "root").healing.unwrap().retry.unwrap()
}

async fn sweep_with(
    remote: &Arc<FakeRemote>,
    settings: &SelfHealing,
    own_release: Option<&str>,
) -> Vec<String> {
    sweep(
        &dispatcher(remote, "dispatcher"),
        &decls(),
        Some(&definitions()),
        settings,
        own_release,
        NOW,
    )
    .await
    .unwrap()
}

#[gpui::test]
async fn a_newer_release_reopens_the_root_once_and_a_second_sweep_does_nothing(
    _cx: &mut TestAppContext,
) {
    let remote = remote_with(&chain(exhausted_under(Some(under(OLD)))));
    let task = remote.body(&task_key());

    let lines = sweep_with(&remote, &settings(), Some(NEW)).await;

    assert_eq!(lines, ["retried fixes#1 after release 0.44.0"]);
    let after = record(&remote);
    let root = found(&after, "root");
    assert_eq!((root.state, root.attempts), (ItemState::Open, 0));
    assert_eq!(root.healing.as_ref().unwrap().environment_count, 0);
    let text = root.retry_text(&Utc, 4).unwrap();
    assert!(
        text.contains("retried after release 0.44.0"),
        "the text says why: {text}"
    );
    let retry = retry_of(&after);
    assert_eq!(retry.next_at, None, "the last round's schedule is cleared");
    assert!(!retry.spent);
    assert_eq!(retry.change_rounds, 1);
    assert_eq!(retry.rounds, 1, "a release round is no scheduled round");
    assert_eq!(retry.round_release.as_deref(), Some(NEW));
    assert_eq!(
        retry.retried,
        Some(Retried::Release {
            release: NEW.to_string(),
            at: crate::triggers::stamp(
                &chrono::DateTime::<Utc>::from_timestamp(NOW as i64, 0).unwrap()
            ),
        })
    );
    assert_eq!(retry.tried, [under(NEW)]);
    let repair = found(&after, "repair");
    assert_eq!(repair.state, ItemState::Closed);
    assert_eq!(
        repair.ended.unwrap().why,
        "superseded by the round after release 0.44.0"
    );
    assert_eq!(root.before, found(&chain(Retry::default()), "root").before);
    assert_eq!(remote.body(&task_key()), task, "the held task stays held");

    let swaps = remote.swaps();
    assert!(sweep_with(&remote, &settings(), Some(NEW)).await.is_empty());
    assert_eq!(record(&remote), after);
    assert_eq!(remote.swaps(), swaps, "nothing written");
}

#[gpui::test]
async fn an_older_equal_or_unparsable_release_starts_no_round(_cx: &mut TestAppContext) {
    for own in ["0.42.9", OLD, "0.44.0-rc.1.", "nightly", "0.44"] {
        let before = chain(exhausted_under(Some(under(OLD))));
        let remote = remote_with(&before);
        assert!(sweep_with(&remote, &settings(), Some(own)).await.is_empty());
        assert_eq!(record(&remote), before, "{own}");
    }
    // A pre-release of the same version is older than the release.
    let before = chain(exhausted_under(Some(under(OLD))));
    let remote = remote_with(&before);
    assert!(
        sweep_with(&remote, &settings(), Some("0.43.0-rc.1"))
            .await
            .is_empty()
    );
    assert_eq!(record(&remote), before);
}

#[gpui::test]
async fn no_release_of_its_own_starts_no_release_round(_cx: &mut TestAppContext) {
    let before = chain(exhausted_under(Some(under(OLD))));
    let remote = remote_with(&before);
    assert!(sweep_with(&remote, &settings(), None).await.is_empty());
    assert_eq!(record(&remote), before);
    assert_eq!(remote.swaps(), 0, "nothing written");
}

#[gpui::test]
async fn a_root_missing_what_it_ran_under_is_filled_in_and_not_reopened(_cx: &mut TestAppContext) {
    let cases = [
        None,
        Some(Under {
            release: Some(OLD.to_string()),
            ..Under::default()
        }),
        Some(Under {
            release: None,
            ..under(OLD)
        }),
    ];
    for missing in cases {
        let remote = remote_with(&chain(exhausted_under(missing.clone())));
        assert!(sweep_with(&remote, &settings(), Some(NEW)).await.is_empty());
        let after = record(&remote);
        let root = found(&after, "root");
        assert_eq!(root.state, ItemState::Exhausted, "{missing:?}");
        let expected = Under {
            release: Some(
                missing
                    .as_ref()
                    .and_then(|under| under.release.clone())
                    .unwrap_or_else(|| NEW.to_string()),
            ),
            ..under(OLD)
        };
        assert_eq!(retry_of(&after).under, Some(expected), "{missing:?}");
        assert_eq!(retry_of(&after).change_rounds, 0);
        assert_eq!(found(&after, "repair").state, ItemState::Exhausted);
    }
}

#[gpui::test]
async fn a_tried_pair_or_spent_change_rounds_start_no_round(_cx: &mut TestAppContext) {
    let tried = chain(Retry {
        tried: vec![under(NEW)],
        ..exhausted_under(Some(under(OLD)))
    });
    let spent = chain(Retry {
        change_rounds: 2,
        ..exhausted_under(Some(under(OLD)))
    });
    for before in [tried, spent] {
        let remote = remote_with(&before);
        assert!(sweep_with(&remote, &settings(), Some(NEW)).await.is_empty());
        assert_eq!(record(&remote), before);
    }

    // The same release at other definitions was not tried there.
    let remote = remote_with(&chain(Retry {
        tried: vec![Under {
            tree: Some("0ther".to_string()),
            ..under(NEW)
        }],
        ..exhausted_under(Some(under(OLD)))
    }));
    assert_eq!(sweep_with(&remote, &settings(), Some(NEW)).await.len(), 1);
    assert_eq!(retry_of(&record(&remote)).tried.len(), 2);
}

#[gpui::test]
async fn retry_on_release_off_or_retries_off_starts_no_round(_cx: &mut TestAppContext) {
    let off = SelfHealing {
        retry_on_release: false,
        ..settings()
    };
    let retries_off = SelfHealing {
        retries: false,
        ..settings()
    };
    for settings in [off, retries_off] {
        let before = chain(exhausted_under(Some(under(OLD))));
        let remote = remote_with(&before);
        assert!(sweep_with(&remote, &settings, Some(NEW)).await.is_empty());
        assert_eq!(record(&remote), before);
    }
}

#[gpui::test]
async fn a_lost_swap_or_a_failed_read_reopens_the_root_exactly_once(_cx: &mut TestAppContext) {
    let before = chain(exhausted_under(Some(under(OLD))));
    let remote = remote_with(&before);

    // The remote cannot be read: nothing opens, and the sweep says why.
    remote.set_unreachable(true);
    let failed = sweep(
        &dispatcher(&remote, "dispatcher"),
        &decls(),
        Some(&definitions()),
        &settings(),
        Some(NEW),
        NOW,
    )
    .await;
    assert!(failed.is_err());
    remote.set_unreachable(false);
    assert_eq!(record(&remote), before);

    // Another dispatcher starts the same round between this one's read and its swap.
    let other = Arc::new(dispatcher(&remote, "other"));
    remote.before_next_swap({
        let other = other.clone();
        move || {
            let lines = futures::FutureExt::now_or_never(sweep(
                &other,
                &decls(),
                Some(&definitions()),
                &settings(),
                Some(NEW),
                NOW,
            ))
            .expect("the remote answers at once")
            .unwrap();
            assert_eq!(lines.len(), 1);
        }
    });
    let lines = sweep_with(&remote, &settings(), Some(NEW)).await;

    assert!(lines.is_empty(), "the lost swap found the root open");
    assert_eq!(remote.lost_swaps(), 1);
    let after = record(&remote);
    assert_eq!(found(&after, "root").state, ItemState::Open);
    let retry = retry_of(&after);
    assert_eq!(retry.change_rounds, 1, "one round counted");
    assert_eq!(retry.tried, [under(NEW)]);
}

/// A record whose root is open again for a round that must run on `round_release` (none: a root
/// with no round release).
fn open_root(round_release: Option<&str>) -> QueueRecord {
    let mut record = chain(Retry {
        round_release: round_release.map(str::to_string),
        ..Retry::default()
    });
    record.items[0].item.state = ItemState::Open;
    record
}

fn guarded_store(remote: &Arc<FakeRemote>, own: Option<&str>) -> RemoteQueueStore {
    dispatcher(remote, "taker").with_release(own.map(str::to_string))
}

fn lane() -> ClaimBy {
    ClaimBy::Lane("build-1".to_string())
}

#[test]
fn may_take_compares_the_round_release_with_the_engine_release() {
    let guarded = open_root(Some(NEW)).items.remove(0).item;
    assert!(!may_take(&guarded, Some(OLD)));
    assert!(!may_take(&guarded, Some("0.44.0-rc.1")));
    assert!(may_take(&guarded, Some(NEW)));
    assert!(may_take(&guarded, Some("0.45.0")));
    assert!(!may_take(&guarded, None));
    assert!(!may_take(&guarded, Some("nightly")));
    assert!(!may_take(&guarded, Some("")));
    let garbled = open_root(Some("garbage")).items.remove(0).item;
    assert!(!may_take(&garbled, Some(NEW)));
    assert!(!may_take(&garbled, Some("0.45.0")));
    let free = open_root(None).items.remove(0).item;
    assert!(may_take(&free, None));
    assert!(may_take(&free, Some("nightly")));
    assert!(may_take(&free, Some(OLD)));
}

#[gpui::test]
async fn an_older_unparsable_or_no_release_skips_a_round_root_and_writes_nothing(
    _cx: &mut TestAppContext,
) {
    for own in [Some(OLD), Some("nightly"), Some(""), None] {
        let before = open_root(Some(NEW));
        let remote = remote_with(&before);
        let store = guarded_store(&remote, own);
        assert!(store.take(QUEUE, lane(), "run-1").await.unwrap().is_none());
        assert!(
            store
                .take_where(QUEUE, lane(), "run-1", |_| true)
                .await
                .unwrap()
                .is_none()
        );
        let planned = store
            .take_planned(QUEUE, lane(), "run-1", |_| Some("root".to_string()))
            .await;
        assert!(planned.taken.unwrap().is_none(), "{own:?}");
        assert_eq!(record(&remote), before, "{own:?}");
        assert_eq!(remote.swaps(), 0, "{own:?}: nothing written");
    }
}

#[gpui::test]
async fn an_equal_or_newer_release_takes_a_round_root(_cx: &mut TestAppContext) {
    for own in [NEW, "0.45.0"] {
        let remote = remote_with(&open_root(Some(NEW)));
        let taken = guarded_store(&remote, Some(own))
            .take(QUEUE, lane(), "run-1")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(taken.id, "root", "{own}");

        let remote = remote_with(&open_root(Some(NEW)));
        let taken = guarded_store(&remote, Some(own))
            .take_where(QUEUE, lane(), "run-1", |_| true)
            .await
            .unwrap();
        assert_eq!(taken.unwrap().id, "root", "{own}");

        let remote = remote_with(&open_root(Some(NEW)));
        let planned = guarded_store(&remote, Some(own))
            .take_planned(QUEUE, lane(), "run-1", |_| Some("root".to_string()))
            .await;
        assert_eq!(planned.taken.unwrap().unwrap().id, "root", "{own}");
    }
}

#[gpui::test]
async fn an_item_without_a_round_release_is_taken_by_any_engine(_cx: &mut TestAppContext) {
    for own in [Some(OLD), Some("nightly"), None] {
        let remote = remote_with(&open_root(None));
        let taken = guarded_store(&remote, own)
            .take(QUEUE, lane(), "run-1")
            .await
            .unwrap();
        assert_eq!(taken.unwrap().id, "root", "{own:?}");

        let remote = remote_with(&open_root(None));
        let planned = guarded_store(&remote, own)
            .take_planned(QUEUE, lane(), "run-1", |_| Some("root".to_string()))
            .await;
        assert_eq!(planned.taken.unwrap().unwrap().id, "root", "{own:?}");
    }
}

#[gpui::test]
async fn a_push_folding_onto_a_guarded_root_is_not_claimed_by_an_older_engine(
    _cx: &mut TestAppContext,
) {
    let text = "schema = 1\n[[queue]]\nname = \"fixes\"\nitem = { title = { type = \"text\" } }\ndedupe = \"title\"\n";
    let decl = bongos_pools_model::parse_queues(text)
        .unwrap()
        .decls
        .remove(0);
    let push = |store: RemoteQueueStore| {
        let decl = decl.clone();
        async move {
            let dedupe = crate::queues::Dedupe {
                decl: &decl,
                kept: bongos_pools_model::STOPS_KEPT,
                seed: None,
                heal: Some(crate::queues::HealBid {
                    engine: "taker",
                    run: "run-heal",
                    max_heals: 5,
                }),
            };
            store
                .enqueue_folding(
                    QUEUE,
                    "pushed",
                    BTreeMap::from([("title".to_string(), "root".to_string())]),
                    None,
                    "desk",
                    Some(dedupe),
                    |_, _, _| Ok(()),
                )
                .await
                .unwrap()
        }
    };
    for own in [Some(OLD), Some("nightly"), None] {
        let remote = remote_with(&open_root(Some(NEW)));
        let pushed = push(guarded_store(&remote, own)).await;
        assert!(pushed.folded, "{own:?}");
        let after = record(&remote);
        let root = found(&after, "root");
        assert_eq!(root.state, ItemState::Open, "{own:?}");
        assert_eq!(root.claim, None, "{own:?}");
        assert_eq!(after.items[0].holder, None, "{own:?}");
    }
    for own in [NEW, "0.45.0"] {
        let remote = remote_with(&open_root(Some(NEW)));
        let pushed = push(guarded_store(&remote, Some(own))).await;
        assert!(pushed.folded, "{own}");
        let after = record(&remote);
        assert_eq!(found(&after, "root").state, ItemState::Claimed, "{own}");
        assert!(after.items[0].holder.is_some(), "{own}");
    }
}

/// The pass's definitions: the same commit and the tree [`NEW_TREE`].
const NEW_TREE: &str = "5eed5eed01234567";

fn changed() -> DefinitionsAt {
    DefinitionsAt {
        commit: "fade0123456789ab".to_string(),
        tree: NEW_TREE.to_string(),
    }
}

async fn sweep_at(
    remote: &Arc<FakeRemote>,
    definitions: &DefinitionsAt,
    settings: &SelfHealing,
    own_release: Option<&str>,
) -> Vec<String> {
    sweep(
        &dispatcher(remote, "dispatcher"),
        &decls(),
        Some(definitions),
        settings,
        own_release,
        NOW,
    )
    .await
    .unwrap()
}

#[gpui::test]
async fn a_changed_tree_reopens_the_root_and_a_new_commit_with_the_same_tree_does_not(
    _cx: &mut TestAppContext,
) {
    // The same tree at a new commit is no change.
    let before = chain(exhausted_under(Some(under(OLD))));
    let remote = remote_with(&before);
    let same_tree = DefinitionsAt {
        commit: "fade0123456789ab".to_string(),
        tree: TREE.to_string(),
    };
    assert!(
        sweep_at(&remote, &same_tree, &settings(), Some(OLD))
            .await
            .is_empty()
    );
    assert_eq!(record(&remote), before);
    assert_eq!(remote.swaps(), 0, "nothing written");

    // A changed tree starts one round, and a second sweep finds the pair tried.
    let lines = sweep_at(&remote, &changed(), &settings(), Some(OLD)).await;
    assert_eq!(lines, ["retried fixes#1 after definitions 5eed5ee"]);
    let after = record(&remote);
    let root = found(&after, "root");
    assert_eq!((root.state, root.attempts), (ItemState::Open, 0));
    let retry = retry_of(&after);
    assert_eq!(retry.change_rounds, 1);
    assert_eq!(retry.rounds, 1, "a definitions round is no scheduled round");
    assert_eq!(retry.next_at, None);
    assert!(!retry.spent);
    assert_eq!(retry.round_release.as_deref(), Some(OLD));
    assert_eq!(
        retry.retried,
        Some(Retried::Definitions {
            tree: NEW_TREE.to_string(),
            at: crate::triggers::stamp(
                &chrono::DateTime::<Utc>::from_timestamp(NOW as i64, 0).unwrap()
            ),
        })
    );
    assert_eq!(
        retry.tried,
        [Under {
            release: Some(OLD.to_string()),
            commit: Some(changed().commit),
            tree: Some(NEW_TREE.to_string()),
        }]
    );
    let repair = found(&after, "repair");
    assert_eq!(repair.state, ItemState::Closed);
    assert_eq!(
        repair.ended.unwrap().why,
        "superseded by the round after definitions 5eed5ee"
    );
    let swaps = remote.swaps();
    assert!(
        sweep_at(&remote, &changed(), &settings(), Some(OLD))
            .await
            .is_empty()
    );
    assert_eq!(remote.swaps(), swaps, "nothing written");
}

#[gpui::test]
async fn a_definitions_round_without_a_release_of_its_own_writes_no_round_release(
    _cx: &mut TestAppContext,
) {
    let remote = remote_with(&chain(exhausted_under(Some(under(OLD)))));
    let lines = sweep_at(&remote, &changed(), &settings(), None).await;
    assert_eq!(lines.len(), 1);
    let retry = retry_of(&record(&remote));
    assert_eq!(retry.round_release, None);
    assert_eq!(retry.tried.len(), 1);
    assert_eq!(retry.tried[0].release, None);
    assert_eq!(retry.tried[0].tree.as_deref(), Some(NEW_TREE));
}

#[gpui::test]
async fn a_tried_tree_or_spent_change_rounds_start_no_definitions_round(_cx: &mut TestAppContext) {
    let tried = chain(Retry {
        tried: vec![Under {
            release: Some(OLD.to_string()),
            commit: None,
            tree: Some(NEW_TREE.to_string()),
        }],
        ..exhausted_under(Some(under(OLD)))
    });
    let spent = chain(Retry {
        change_rounds: 2,
        ..exhausted_under(Some(under(OLD)))
    });
    for before in [tried, spent] {
        let remote = remote_with(&before);
        assert!(
            sweep_at(&remote, &changed(), &settings(), Some(OLD))
                .await
                .is_empty()
        );
        assert_eq!(record(&remote), before);
    }
}

#[gpui::test]
async fn retry_on_definitions_off_starts_no_definitions_round(_cx: &mut TestAppContext) {
    let off = SelfHealing {
        retry_on_definitions: false,
        ..settings()
    };
    let before = chain(exhausted_under(Some(under(OLD))));
    let remote = remote_with(&before);
    assert!(
        sweep_at(&remote, &changed(), &off, Some(OLD))
            .await
            .is_empty()
    );
    assert_eq!(record(&remote), before);
    assert_eq!(remote.swaps(), 0, "nothing written");
}

async fn sweep_now(
    remote: &Arc<FakeRemote>,
    definitions: &DefinitionsAt,
    settings: &SelfHealing,
    own_release: Option<&str>,
    now: u64,
) -> Vec<String> {
    sweep(
        &dispatcher(remote, "dispatcher"),
        &decls(),
        Some(definitions),
        settings,
        own_release,
        now,
    )
    .await
    .unwrap()
}

/// Unix seconds of the scheduled round after `rounds` rounds, for a chain that ended at `at`, as
/// the exhaustion writes it.
fn due(settings: &SelfHealing, rounds: u32, at: u64) -> u64 {
    let minutes = bongos_pools_model::retry::delay(
        u64::from(settings.retry_first_delay_minutes),
        u64::from(settings.retry_factor),
        rounds,
    );
    at + minutes * 60
}

/// Exhausts the root again under `under` at `at`, writing its record as the exhaustion does: the
/// next scheduled round while rounds are left (a park only while both change switches are off),
/// and spent when no round of either kind is left.
fn exhaust_again(remote: &FakeRemote, settings: &SelfHealing, under: Under, park: bool, at: u64) {
    let mut after = record(remote);
    let root = after
        .items
        .iter_mut()
        .find(|remote| remote.item.id == "root")
        .unwrap();
    root.item.state = ItemState::Exhausted;
    root.item.attempts = 3;
    let retry = root.item.healing.as_mut().unwrap().retry.as_mut().unwrap();
    retry.under = Some(under);
    let changes = settings.retry_on_release || settings.retry_on_definitions;
    let scheduled = (!park || !changes) && retry.rounds < settings.retry_rounds;
    retry.next_at = scheduled.then(|| due(settings, retry.rounds, at));
    let change_left = changes && retry.change_rounds < settings.change_rounds;
    retry.spent = retry.next_at.is_none() && !change_left;
    remote.put(queue_key(QUEUE).unwrap(), &toml::to_string(&after).unwrap());
}

/// A root exhausted under [`OLD`] at [`NOW`] with no round run yet, its first scheduled round
/// due as `settings` schedule it.
fn first_exhausted(settings: &SelfHealing) -> QueueRecord {
    chain(Retry {
        under: Some(under(OLD)),
        next_at: Some(due(settings, 0, NOW)),
        ..Retry::default()
    })
}

fn at_stamp(now: u64) -> String {
    crate::triggers::stamp(&chrono::DateTime::<Utc>::from_timestamp(now as i64, 0).unwrap())
}

#[gpui::test]
async fn a_root_retries_at_each_delay_and_stops_after_the_last_scheduled_round(
    _cx: &mut TestAppContext,
) {
    let settings = settings();
    assert_eq!(settings.retry_rounds, 4);
    let remote = remote_with(&first_exhausted(&settings));
    let mut next = due(&settings, 0, NOW);
    for round in 1..=settings.retry_rounds {
        let swaps = remote.swaps();
        assert!(
            sweep_now(&remote, &definitions(), &settings, Some(OLD), next - 1)
                .await
                .is_empty(),
            "round {round} waits for its time"
        );
        assert_eq!(remote.swaps(), swaps, "nothing written before the time");

        let lines = sweep_now(&remote, &definitions(), &settings, Some(OLD), next).await;
        assert_eq!(
            lines,
            [format!("retried fixes#1 after scheduled round {round}")]
        );
        let after = record(&remote);
        let root = found(&after, "root");
        assert_eq!((root.state, root.attempts), (ItemState::Open, 0));
        let retry = retry_of(&after);
        assert_eq!(retry.rounds, round);
        assert_eq!(
            retry.change_rounds, 0,
            "a scheduled round is no change round"
        );
        assert_eq!(retry.next_at, None);
        assert!(!retry.spent);
        assert_eq!(retry.round_release.as_deref(), Some(OLD));
        assert_eq!(
            retry.retried,
            Some(Retried::Schedule {
                round,
                at: at_stamp(next),
            })
        );
        if round == 1 {
            let repair = found(&after, "repair");
            assert_eq!(repair.state, ItemState::Closed);
            assert_eq!(
                repair.ended.unwrap().why,
                "superseded by the round after scheduled round 1"
            );
        }

        // The round runs a while and exhausts again; the next round waits the next delay.
        let ended = next + 600;
        exhaust_again(&remote, &settings, under(OLD), false, ended);
        if round < settings.retry_rounds {
            next = due(&settings, round, ended);
            assert_eq!(retry_of(&record(&remote)).next_at, Some(next));
        }
    }
    let after = record(&remote);
    assert_eq!(retry_of(&after).next_at, None, "every scheduled round ran");
    let swaps = remote.swaps();
    assert!(
        sweep_now(
            &remote,
            &definitions(),
            &settings,
            Some(OLD),
            next + 10_000_000
        )
        .await
        .is_empty()
    );
    assert_eq!(record(&remote), after);
    assert_eq!(remote.swaps(), swaps, "nothing written");
}

#[gpui::test]
async fn a_round_that_exhausts_again_waits_the_next_delay(_cx: &mut TestAppContext) {
    let settings = settings();
    let remote = remote_with(&first_exhausted(&settings));
    let first = due(&settings, 0, NOW);
    assert_eq!(
        sweep_now(&remote, &definitions(), &settings, Some(OLD), first)
            .await
            .len(),
        1
    );
    exhaust_again(&remote, &settings, under(OLD), false, first);
    let second = due(&settings, 1, first);
    assert_eq!(
        second - first,
        2 * (first - NOW),
        "the delay grows by the factor"
    );

    // Neither the old time again nor just before the new one starts a round.
    for now in [first, first + (first - NOW), second - 1] {
        assert!(
            sweep_now(&remote, &definitions(), &settings, Some(OLD), now)
                .await
                .is_empty(),
            "{now}"
        );
    }
    assert_eq!(
        sweep_now(&remote, &definitions(), &settings, Some(OLD), second).await,
        ["retried fixes#1 after scheduled round 2"]
    );
    assert_eq!(retry_of(&record(&remote)).rounds, 2);
}

#[gpui::test]
async fn the_same_next_at_never_starts_two_rounds(_cx: &mut TestAppContext) {
    let settings = settings();
    let first = due(&settings, 0, NOW);

    // Two sweeps at the same time: the second finds the root open.
    let remote = remote_with(&first_exhausted(&settings));
    assert_eq!(
        sweep_now(&remote, &definitions(), &settings, Some(OLD), first)
            .await
            .len(),
        1
    );
    let after = record(&remote);
    assert!(
        sweep_now(&remote, &definitions(), &settings, Some(OLD), first)
            .await
            .is_empty()
    );
    assert_eq!(record(&remote), after);

    // Another dispatcher starts the round between this one's read and its swap.
    let remote = remote_with(&first_exhausted(&settings));
    let other = Arc::new(dispatcher(&remote, "other"));
    remote.before_next_swap({
        let other = other.clone();
        let settings = settings.clone();
        move || {
            let lines = futures::FutureExt::now_or_never(sweep(
                &other,
                &decls(),
                Some(&definitions()),
                &settings,
                Some(OLD),
                first,
            ))
            .expect("the remote answers at once")
            .unwrap();
            assert_eq!(lines.len(), 1);
        }
    });
    assert!(
        sweep_now(&remote, &definitions(), &settings, Some(OLD), first)
            .await
            .is_empty()
    );
    assert_eq!(remote.lost_swaps(), 1);
    assert_eq!(retry_of(&record(&remote)).rounds, 1, "one round counted");

    // The record changed only its schedule since the read (a stale read): the re-check sees
    // another next_at and starts nothing.
    let remote = remote_with(&first_exhausted(&settings));
    let later = {
        let mut later = first_exhausted(&settings);
        later.items[0]
            .item
            .healing
            .as_mut()
            .unwrap()
            .retry
            .as_mut()
            .unwrap()
            .next_at = Some(first + 60);
        later
    };
    remote.before_next_swap({
        let remote = remote.clone();
        let later = later.clone();
        move || remote.put(queue_key(QUEUE).unwrap(), &toml::to_string(&later).unwrap())
    });
    assert!(
        sweep_now(&remote, &definitions(), &settings, Some(OLD), first)
            .await
            .is_empty()
    );
    assert_eq!(remote.lost_swaps(), 1);
    assert_eq!(record(&remote), later, "nothing started");
}

#[gpui::test]
async fn no_scheduled_rounds_or_no_next_at_never_schedules(_cx: &mut TestAppContext) {
    let none = SelfHealing {
        retry_rounds: 0,
        ..settings()
    };
    let before = chain(Retry {
        under: Some(under(OLD)),
        next_at: Some(NOW),
        ..Retry::default()
    });
    let spent = SelfHealing {
        retry_rounds: 1,
        ..settings()
    };
    let ran = chain(Retry {
        under: Some(under(OLD)),
        rounds: 1,
        next_at: Some(NOW),
        ..Retry::default()
    });
    let unscheduled = chain(Retry {
        under: Some(under(OLD)),
        ..Retry::default()
    });
    for (settings, before) in [(none, before), (spent, ran), (settings(), unscheduled)] {
        let remote = remote_with(&before);
        assert!(
            sweep_now(
                &remote,
                &definitions(),
                &settings,
                Some(OLD),
                NOW + 10_000_000
            )
            .await
            .is_empty()
        );
        assert_eq!(record(&remote), before);
        assert_eq!(remote.swaps(), 0, "nothing written");
    }
}

/// A chain parked by a diagnosis of the engine, exhausted under [`OLD`] at [`NOW`] as `settings`
/// schedule a park.
fn parked_chain(settings: &SelfHealing) -> Arc<FakeRemote> {
    let remote = remote_with(&chain(Retry {
        reason: bongos_pools_model::ExhaustReason::Diagnosis {
            target: bongos_pools_model::Target::Engine,
            filed: None,
        },
        ..Retry::default()
    }));
    exhaust_again(&remote, settings, under(OLD), true, NOW);
    remote
}

#[gpui::test]
async fn a_parked_root_rounds_at_its_next_at_only_while_both_change_switches_are_off(
    _cx: &mut TestAppContext,
) {
    let off = SelfHealing {
        retry_on_release: false,
        retry_on_definitions: false,
        ..settings()
    };
    let remote = parked_chain(&off);
    let next = due(&off, 0, NOW);
    assert_eq!(retry_of(&record(&remote)).next_at, Some(next));
    assert!(
        sweep_now(&remote, &changed(), &off, Some(NEW), next - 1)
            .await
            .is_empty(),
        "a change starts nothing with both switches off"
    );
    assert_eq!(
        sweep_now(&remote, &changed(), &off, Some(NEW), next).await,
        ["retried fixes#1 after scheduled round 1"]
    );

    let release_only = SelfHealing {
        retry_on_definitions: false,
        ..settings()
    };
    let definitions_only = SelfHealing {
        retry_on_release: false,
        ..settings()
    };
    for (settings, line) in [
        (release_only, "retried fixes#1 after release 0.44.0"),
        (
            definitions_only,
            "retried fixes#1 after definitions 5eed5ee",
        ),
    ] {
        let remote = parked_chain(&settings);
        let before = record(&remote);
        assert_eq!(
            retry_of(&before).next_at,
            None,
            "the park waits for a change"
        );
        assert!(
            sweep_now(
                &remote,
                &definitions(),
                &settings,
                Some(OLD),
                NOW + 10_000_000
            )
            .await
            .is_empty()
        );
        assert_eq!(record(&remote), before);
        assert_eq!(
            sweep_now(&remote, &changed(), &settings, Some(NEW), NOW + 10_000_000).await,
            [line]
        );
    }
}

#[gpui::test]
async fn fifty_passes_start_at_most_the_scheduled_and_change_rounds(_cx: &mut TestAppContext) {
    let settings = settings();
    let remote = remote_with(&first_exhausted(&settings));
    let mut now = NOW;
    let mut started = 0;
    for pass in 0..50u32 {
        // Every pass runs a newer release at a new tree, so a change is always there to round on.
        now += 100_000;
        let release = format!("0.{}.0", 44 + pass);
        let definitions = DefinitionsAt {
            commit: format!("c{pass:015}"),
            tree: format!("7{pass:015}"),
        };
        let lines = sweep_now(&remote, &definitions, &settings, Some(&release), now).await;
        assert!(lines.len() <= 1, "one round per sweep: {lines:?}");
        if !lines.is_empty() {
            started += 1;
            exhaust_again(
                &remote,
                &settings,
                Under {
                    release: Some(release),
                    commit: Some(definitions.commit),
                    tree: Some(definitions.tree),
                },
                false,
                now + 600,
            );
        }
    }
    assert_eq!(started, settings.retry_rounds + settings.change_rounds);
    let retry = retry_of(&record(&remote));
    assert_eq!(
        (retry.rounds, retry.change_rounds),
        (settings.retry_rounds, settings.change_rounds)
    );
    assert!(retry.spent);
}

#[gpui::test]
async fn a_failed_swap_leaves_next_at_so_the_next_pass_rounds(_cx: &mut TestAppContext) {
    let settings = settings();
    let before = first_exhausted(&settings);
    let remote = remote_with(&before);
    let first = due(&settings, 0, NOW);
    remote.before_next_swap({
        let remote = remote.clone();
        move || remote.set_unreachable(true)
    });
    assert!(
        sweep_now(&remote, &definitions(), &settings, Some(OLD), first)
            .await
            .is_empty()
    );
    remote.set_unreachable(false);
    assert_eq!(record(&remote), before, "the schedule is left");
    assert_eq!(
        sweep_now(&remote, &definitions(), &settings, Some(OLD), first + 60).await,
        ["retried fixes#1 after scheduled round 1"]
    );
}

/// The item fields a diagnosis queue declares.
const DIAGNOSIS_FIELDS: &str = "item = { target = { type = \"text\" }, reason = { type = \"text\" }, subject = { type = \"text\" }, signature = { type = \"text\" } }";

/// The queue an engine diagnosis files into, when set.
const ENGINE_QUEUE: &str = "engine";

fn queues(text: &str) -> Vec<QueueDecl> {
    bongos_pools_model::parse_queues(&format!("schema = 1\n{text}"))
        .unwrap()
        .decls
}

/// The fix queue and [`ENGINE_QUEUE`], both taking a diagnosis and folding on its `signature`.
fn decls() -> Vec<QueueDecl> {
    queues(&format!(
        "[[queue]]\nname = \"{QUEUE}\"\n{DIAGNOSIS_FIELDS}\ndedupe = \"signature\"\n\
         [[queue]]\nname = \"{ENGINE_QUEUE}\"\n{DIAGNOSIS_FIELDS}\ndedupe = \"signature\"\n"
    ))
}

/// A chain whose root a diagnosis blaming `target` parked, exhausted under [`OLD`] at [`NOW`]
/// as `settings` schedule a park, with nothing filed yet.
fn parked_on(target: Target, settings: &SelfHealing) -> Arc<FakeRemote> {
    let remote = remote_with(&chain(Retry {
        reason: ExhaustReason::Diagnosis {
            target,
            filed: None,
        },
        ..Retry::default()
    }));
    exhaust_again(&remote, settings, under(OLD), true, NOW);
    remote
}

async fn sweep_decls(
    remote: &Arc<FakeRemote>,
    decls: &[QueueDecl],
    settings: &SelfHealing,
) -> Vec<String> {
    sweep(
        &dispatcher(remote, "dispatcher"),
        decls,
        Some(&definitions()),
        settings,
        Some(OLD),
        NOW,
    )
    .await
    .unwrap()
}

/// The items of the record of `queue`, none when it has no record.
fn items_of(remote: &FakeRemote, queue: &str) -> Vec<Item> {
    remote
        .body(&queue_key(queue).unwrap())
        .map(|body| toml::from_str::<QueueRecord>(&body).unwrap())
        .map(|record| record.items.into_iter().map(|remote| remote.item).collect())
        .unwrap_or_default()
}

/// The items of `queue` a diagnosis filed (the ones with a `subject` field).
fn filed_in(remote: &FakeRemote, queue: &str) -> Vec<Item> {
    items_of(remote, queue)
        .into_iter()
        .filter(|item| item.fields.contains_key("subject"))
        .collect()
}

fn reason_of(remote: &FakeRemote) -> ExhaustReason {
    retry_of(&record(remote)).reason
}

/// Asserts `item` is the plain item a diagnosis of the root blaming `target` files.
fn assert_plain_diagnosis(item: &Item, target: &str) {
    assert_eq!(
        item.fields,
        BTreeMap::from([
            ("target".to_string(), target.to_string()),
            ("reason".to_string(), format!("diagnosis-{target}")),
            ("subject".to_string(), "root".to_string()),
            ("signature".to_string(), format!("diagnosis-root-{target}")),
        ])
    );
    assert_eq!((item.state, item.attempts), (ItemState::Open, 0));
    assert!(item.before.is_empty() && item.after.is_empty());
    let healing = item.healing.as_ref().unwrap();
    assert_eq!(healing.subject, None, "no repair chain");
    assert_eq!(healing.retry, None, "no retry record");
    assert_eq!(
        (healing.depth, healing.person.as_ref()),
        (0, None),
        "no seed"
    );
    assert_eq!(healing.heals, 0, "no heal");
}

#[gpui::test]
async fn a_definitions_diagnosis_uses_no_attempt_parks_and_files_one_plain_item(
    _cx: &mut TestAppContext,
) {
    // The run that declares the diagnosis uses no attempt and parks the item.
    let settled = crate::attempt_count_tests::settle(
        Some(AttemptFacts {
            reason: FailureReason::ProgramDeclared,
            detail: "it ended".to_string(),
            declared: Some(DIAGNOSIS_DEFINITIONS.to_string()),
            changed: None,
        }),
        Some(&crate::attempt_count_tests::rule(true)),
        true,
    );
    assert_eq!((settled.state, settled.attempts), (ItemState::Exhausted, 1));
    let reason = settled.healing.unwrap().retry.unwrap().reason;
    assert_eq!(
        reason,
        ExhaustReason::Diagnosis {
            target: Target::Definitions,
            filed: None,
        }
    );

    let settings = settings();
    let remote = parked_on(Target::Definitions, &settings);
    let text = found(&record(&remote), "root").retry_text(&Utc, 4).unwrap();
    assert!(
        text.contains("waits for a new release or definitions"),
        "the park waits for a change: {text}"
    );

    let lines = sweep_decls(&remote, &decls(), &settings).await;

    assert_eq!(lines, ["filed the diagnosis of fixes#1 as fixes#3"]);
    let filed = filed_in(&remote, QUEUE);
    assert_eq!(filed.len(), 1, "exactly one item");
    assert_plain_diagnosis(&filed[0], "definitions");
    let root = found(&record(&remote), "root");
    assert_eq!((root.state, root.attempts), (ItemState::Exhausted, 3));
    assert_eq!(
        reason_of(&remote),
        ExhaustReason::Diagnosis {
            target: Target::Definitions,
            filed: Some("fixes#3".to_string()),
        }
    );
    assert!(
        filed_in(&remote, ENGINE_QUEUE).is_empty(),
        "nothing in the engine queue"
    );

    // Filed once: the next pass writes nothing.
    let swaps = remote.swaps();
    assert!(sweep_decls(&remote, &decls(), &settings).await.is_empty());
    assert_eq!(remote.swaps(), swaps, "nothing written");
    assert_eq!(filed_in(&remote, QUEUE).len(), 1);
}

/// The fix queue as the README declares it.
const README_FIXES: &str = "[[queue]]\nname = \"fixes\"\ndedupe = \"signature\"\nitem = { run = { type = \"text\", optional = true }, workflow = { type = \"text\", optional = true }, task = { type = \"text\", optional = true }, reason = { type = \"text\" }, class = { type = \"text\", optional = true }, evidence = { type = \"text\", optional = true }, run_name = { type = \"text\", optional = true }, failing_tests = { type = \"text\", optional = true }, target = { type = \"text\", optional = true }, subject = { type = \"text\", optional = true }, signature = { type = \"text\" } }\n";

#[gpui::test]
async fn a_fix_queue_declared_as_the_readme_documents_takes_a_diagnosis(_cx: &mut TestAppContext) {
    let settings = settings();
    let remote = parked_on(Target::Definitions, &settings);

    let lines = sweep_decls(&remote, &queues(README_FIXES), &settings).await;

    assert_eq!(lines, ["filed the diagnosis of fixes#1 as fixes#3"]);
    let filed = filed_in(&remote, QUEUE);
    assert_eq!(filed.len(), 1, "exactly one item");
    assert_plain_diagnosis(&filed[0], "definitions");
}

#[gpui::test]
async fn an_engine_diagnosis_with_no_engine_queue_files_nothing_and_shows_the_target(
    _cx: &mut TestAppContext,
) {
    let settings = settings();
    assert_eq!(settings.engine_queue, None);
    let remote = parked_on(Target::Engine, &settings);
    let before = record(&remote);

    assert!(sweep_decls(&remote, &decls(), &settings).await.is_empty());

    assert_eq!(record(&remote), before, "nothing filed or written");
    assert_eq!(remote.swaps(), 0);
    assert_eq!(
        reason_of(&remote),
        ExhaustReason::Diagnosis {
            target: Target::Engine,
            filed: None,
        },
        "the target stays recorded"
    );
    assert!(remote.body(&queue_key(ENGINE_QUEUE).unwrap()).is_none());

    // With an engine queue set, the same root files there.
    let with_queue = SelfHealing {
        engine_queue: Some(ENGINE_QUEUE.to_string()),
        ..settings
    };
    assert_eq!(
        sweep_decls(&remote, &decls(), &with_queue).await,
        ["filed the diagnosis of fixes#1 as engine#1"]
    );
    let filed = filed_in(&remote, ENGINE_QUEUE);
    assert_eq!(filed.len(), 1);
    assert_plain_diagnosis(&filed[0], "engine");
    assert!(filed_in(&remote, QUEUE).is_empty());
    assert_eq!(
        reason_of(&remote),
        ExhaustReason::Diagnosis {
            target: Target::Engine,
            filed: Some("engine#1".to_string()),
        }
    );
}

#[gpui::test]
async fn an_undeclared_queue_or_one_without_dedupe_is_refused_and_leaves_filed_empty(
    _cx: &mut TestAppContext,
) {
    let settings = settings();
    let engine_settings = SelfHealing {
        engine_queue: Some(ENGINE_QUEUE.to_string()),
        ..settings.clone()
    };
    let no_dedupe = queues(&format!(
        "[[queue]]\nname = \"{QUEUE}\"\n{DIAGNOSIS_FIELDS}\n"
    ));
    let no_subject = queues(&format!(
        "[[queue]]\nname = \"{QUEUE}\"\nitem = {{ target = {{ type = \"text\" }}, reason = {{ type = \"text\" }}, signature = {{ type = \"text\" }} }}\ndedupe = \"signature\"\n"
    ));
    let only_fixes = queues(&format!(
        "[[queue]]\nname = \"{QUEUE}\"\n{DIAGNOSIS_FIELDS}\ndedupe = \"signature\"\n"
    ));
    let engine_no_dedupe = queues(&format!(
        "[[queue]]\nname = \"{ENGINE_QUEUE}\"\n{DIAGNOSIS_FIELDS}\n"
    ));
    for (target, decls, settings, refusal) in [
        (
            Target::Definitions,
            no_dedupe,
            &settings,
            "a diagnosis queue must declare dedupe".to_string(),
        ),
        (
            Target::Definitions,
            no_subject,
            &settings,
            format!("queue `{QUEUE}` has no item field `subject`"),
        ),
        (
            Target::Definitions,
            Vec::new(),
            &settings,
            format!("queue {QUEUE} is not declared"),
        ),
        (
            Target::Engine,
            only_fixes,
            &engine_settings,
            format!("queue {ENGINE_QUEUE} is not declared"),
        ),
        (
            Target::Engine,
            engine_no_dedupe,
            &engine_settings,
            "a diagnosis queue must declare dedupe".to_string(),
        ),
    ] {
        let remote = parked_on(target, settings);

        let lines = sweep_decls(&remote, &decls, settings).await;

        assert_eq!(
            lines,
            [format!("the diagnosis of fixes#1 was not filed: {refusal}")]
        );
        assert_eq!(
            reason_of(&remote),
            ExhaustReason::Diagnosis {
                target,
                filed: None,
            },
            "{refusal}"
        );
        assert!(filed_in(&remote, QUEUE).is_empty(), "{refusal}");
        assert!(filed_in(&remote, ENGINE_QUEUE).is_empty(), "{refusal}");
        let notes = found(&record(&remote), "root").link_notes;
        assert_eq!(notes.len(), 1);
        assert_eq!(
            notes[0].text,
            format!("the diagnosis was not filed: {refusal}"),
            "the refusal is shown on the item"
        );

        // Shown once: the next pass writes nothing more.
        let swaps = remote.swaps();
        assert!(sweep_decls(&remote, &decls, settings).await.is_empty());
        assert_eq!(remote.swaps(), swaps, "{refusal}");
    }
}

#[gpui::test]
async fn a_crash_after_the_park_files_once_on_the_next_pass_and_a_second_filing_folds(
    _cx: &mut TestAppContext,
) {
    let settings = settings();
    let remote = parked_on(Target::Definitions, &settings);

    // The push lands and the swap that records it fails, as a crash between the two would.
    remote.before_next_swap({
        let remote = remote.clone();
        move || {
            let again = remote.clone();
            remote.before_next_swap(move || again.set_unreachable(true));
        }
    });
    assert!(sweep_decls(&remote, &decls(), &settings).await.is_empty());
    remote.set_unreachable(false);
    assert_eq!(filed_in(&remote, QUEUE).len(), 1, "the push landed");
    assert_eq!(
        reason_of(&remote),
        ExhaustReason::Diagnosis {
            target: Target::Definitions,
            filed: None,
        },
        "nothing recorded as filed"
    );

    // The next pass files again: the push folds into the same item, then `filed` is written.
    assert_eq!(
        sweep_decls(&remote, &decls(), &settings).await,
        ["filed the diagnosis of fixes#1 as fixes#3"]
    );
    let filed = filed_in(&remote, QUEUE);
    assert_eq!(filed.len(), 1, "still one item");
    assert_eq!(filed[0].seq, 3);
    assert_eq!(filed[0].healing.as_ref().unwrap().count, 2, "two filings");
    assert_eq!(
        reason_of(&remote),
        ExhaustReason::Diagnosis {
            target: Target::Definitions,
            filed: Some("fixes#3".to_string()),
        }
    );
    let swaps = remote.swaps();
    assert!(sweep_decls(&remote, &decls(), &settings).await.is_empty());
    assert_eq!(remote.swaps(), swaps, "filed: nothing written");
}

#[gpui::test]
async fn two_concurrent_filers_fold_into_one_item(_cx: &mut TestAppContext) {
    let settings = settings();
    let remote = parked_on(Target::Definitions, &settings);
    let other = Arc::new(dispatcher(&remote, "other"));
    remote.before_next_swap({
        let other = other.clone();
        let settings = settings.clone();
        move || {
            let lines = futures::FutureExt::now_or_never(sweep(
                &other,
                &decls(),
                Some(&definitions()),
                &settings,
                Some(OLD),
                NOW,
            ))
            .expect("the remote answers at once")
            .unwrap();
            assert_eq!(lines, ["filed the diagnosis of fixes#1 as fixes#3"]);
        }
    });

    let lines = sweep_decls(&remote, &decls(), &settings).await;

    assert!(lines.is_empty(), "the other filer recorded it first");
    assert_eq!(remote.lost_swaps(), 1);
    let filed = filed_in(&remote, QUEUE);
    assert_eq!(filed.len(), 1, "one item");
    assert_eq!(filed[0].healing.as_ref().unwrap().count, 2, "both pushes");
    assert_eq!(
        reason_of(&remote),
        ExhaustReason::Diagnosis {
            target: Target::Definitions,
            filed: Some("fixes#3".to_string()),
        }
    );
}

#[gpui::test]
async fn a_new_tree_releases_the_parked_root(_cx: &mut TestAppContext) {
    let settings = settings();

    // Filed first, then a new tree starts the definitions round.
    let remote = parked_on(Target::Definitions, &settings);
    assert_eq!(sweep_decls(&remote, &decls(), &settings).await.len(), 1);
    assert_eq!(
        sweep_at(&remote, &changed(), &settings, Some(OLD)).await,
        ["retried fixes#1 after definitions 5eed5ee"]
    );
    let root = found(&record(&remote), "root");
    assert_eq!((root.state, root.attempts), (ItemState::Open, 0));
    assert_eq!(filed_in(&remote, QUEUE).len(), 1, "nothing filed again");

    // A new tree in the pass that would file releases the root and files nothing.
    let remote = parked_on(Target::Definitions, &settings);
    assert_eq!(
        sweep_at(&remote, &changed(), &settings, Some(OLD)).await,
        ["retried fixes#1 after definitions 5eed5ee"]
    );
    assert_eq!(found(&record(&remote), "root").state, ItemState::Open);
    assert!(filed_in(&remote, QUEUE).is_empty());
    assert_eq!(
        reason_of(&remote),
        ExhaustReason::Diagnosis {
            target: Target::Definitions,
            filed: None,
        }
    );
}
