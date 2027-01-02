use std::collections::BTreeMap;
use std::sync::Arc;

use bongos_hosted_model::{DefinitionsAt, SelfHealing};
use bongos_pools_model::{Healing, Item, ItemState, Link, LinkKind, Retried, Retry, Stamp, Under};
use bongos_project_repo_model::authority::{RecordKey, RetryPolicy};
use chrono::Utc;
use gpui::TestAppContext;

use crate::hosted_retries::sweep;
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
