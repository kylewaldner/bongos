//! Replays of a failed run of self-healing's retries, from an empty fix queue with no retry
//! records to healed fixes, over the fake remote and a clock the test moves. Only the store, the
//! attempt counting and the sweep drive the queue, so the replays hold whatever the rules inside
//! them become. Nothing sleeps or reads the wall clock.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use bongos_hosted::finish::class_word;
use bongos_hosted_model::note::{EndClass, HostedRun};
use bongos_hosted_model::{DefinitionsAt, SelfHealing};
use bongos_pools_model::{
    AttemptFacts, AttemptKind, ClaimBy, DIAGNOSIS_DEFINITIONS, Ended, ExhaustReason, Healing, Item,
    ItemState, QueueDecl, Retried, Retry, Target, Under,
};
use bongos_project_repo_model::authority::RetryPolicy;
use bongos_workflow_model::FailureReason;
use chrono::{DateTime, Utc};
use gpui::TestAppContext;

use crate::hosted_retries::sweep;
use crate::queues::{QueueLimits, RepairRule, count_end};
use crate::remote_queues::{QueueRecord, RemoteQueueStore, needs_you_key, queue_key};
use crate::remote_queues_tests::{held_for, put_halted_for, released_by_fix, task_before};
use crate::remote_test_support::{Clock, FakeRemote, InstantWaiter, engine};

const QUEUE: &str = "fixes";
/// The release the failed run ran.
const OLD: &str = "0.43.0";
/// The newer release injected later.
const NEW: &str = "0.44.0";
const COMMIT: &str = "c0ffee0123456789";
const TREE: &str = "7ee7ee0123456789";
/// The hosted engine that ran the failed run, on [`OLD`].
const OLD_ENGINE: &str = "hosted-old";
/// A hosted engine on [`NEW`].
const NEW_ENGINE: &str = "hosted-new";
/// How long each attempt waits to be taken and then runs, in seconds: a missing binary or a lost
/// runner ends it fast, so the whole failed run ends before the first scheduled round is due.
const ATTEMPT_SECONDS: u64 = 30;
/// The attempts a fix gets.
const MAX_ATTEMPTS: u32 = 3;

fn definitions() -> DefinitionsAt {
    DefinitionsAt {
        commit: COMMIT.to_string(),
        tree: TREE.to_string(),
    }
}

/// The definitions after a change of their tree.
fn changed() -> DefinitionsAt {
    DefinitionsAt {
        commit: "fade0123456789ab".to_string(),
        tree: "5eed5eed01234567".to_string(),
    }
}

fn under(release: &str) -> Under {
    Under {
        release: Some(release.to_string()),
        commit: Some(COMMIT.to_string()),
        tree: Some(TREE.to_string()),
    }
}

/// The fix queue, declaring what a diagnosis files and folding on `signature`.
fn decls() -> Vec<QueueDecl> {
    let text = format!(
        "schema = 1\n[[queue]]\nname = \"{QUEUE}\"\nitem = {{ target = {{ type = \"text\" }}, reason = {{ type = \"text\" }}, subject = {{ type = \"text\" }}, signature = {{ type = \"text\" }} }}\ndedupe = \"signature\"\n"
    );
    bongos_pools_model::parse_queues(&text).unwrap().decls
}

fn stamp_at(seconds: u64) -> String {
    crate::triggers::stamp(&DateTime::<Utc>::from_timestamp(seconds as i64, 0).unwrap())
}

/// A missing interpreter, with (`own_commit`) or without a commit of the run's own.
fn missing_binary(own_commit: bool) -> AttemptFacts {
    AttemptFacts {
        reason: FailureReason::ProgramInterpreterMissing,
        detail: "python3: command not found".to_string(),
        declared: None,
        changed: Some(own_commit),
    }
}

fn definitions_diagnosis() -> AttemptFacts {
    AttemptFacts {
        reason: FailureReason::ProgramDeclared,
        detail: "the definitions name a missing step".to_string(),
        declared: Some(DIAGNOSIS_DEFINITIONS.to_string()),
        changed: Some(false),
    }
}

/// A fix item and the task it holds halted.
#[derive(Clone, Debug)]
struct Fix {
    id: String,
    name: String,
    task: String,
}

/// One replay: the remote, the clock every engine reads, the settings in code, and the engines of
/// the failed run (a hosted engine and the dispatcher, both on [`OLD`]).
struct Replay {
    remote: Arc<FakeRemote>,
    clock: Clock,
    settings: SelfHealing,
    hosted: RemoteQueueStore,
    dispatcher: RemoteQueueStore,
    runs: AtomicU64,
}

impl Replay {
    /// An empty remote: no queue record, no retry record.
    fn new() -> Replay {
        let remote = Arc::new(FakeRemote::default());
        let clock = Clock::new();
        let settings = SelfHealing::on_for_tests(QUEUE).with_retries();
        let hosted = store(&remote, &clock, &settings, OLD_ENGINE, OLD);
        let dispatcher = store(&remote, &clock, &settings, "dispatcher", OLD);
        assert!(remote.body(&queue_key(QUEUE).unwrap()).is_none());
        Replay {
            remote,
            clock,
            settings,
            hosted,
            dispatcher,
            runs: AtomicU64::new(7000),
        }
    }

    fn engine_on(&self, name: &str, release: &str) -> RemoteQueueStore {
        store(&self.remote, &self.clock, &self.settings, name, release)
    }

    fn now(&self) -> String {
        stamp_at(self.clock.seconds())
    }

    fn record(&self) -> QueueRecord {
        toml::from_str(&self.remote.body(&queue_key(QUEUE).unwrap()).unwrap()).unwrap()
    }

    fn item(&self, id: &str) -> Item {
        self.record()
            .items
            .into_iter()
            .find(|remote| remote.item.id == id)
            .unwrap()
            .item
    }

    fn retry(&self, id: &str) -> Retry {
        self.item(id).healing.unwrap().retry.unwrap()
    }

    /// The repair of `subject` filed by self-healing.
    fn repair_of(&self, subject: &str) -> Item {
        let mut repairs: Vec<Item> = self
            .record()
            .items
            .into_iter()
            .map(|remote| remote.item)
            .filter(|item| {
                item.healing
                    .as_ref()
                    .is_some_and(|healing| healing.subject.as_deref() == Some(subject))
            })
            .collect();
        assert_eq!(repairs.len(), 1, "one repair of {subject}");
        repairs.remove(0)
    }

    /// The items a diagnosis filed (the ones naming a `subject`).
    fn diagnoses(&self) -> Vec<Item> {
        self.record()
            .items
            .into_iter()
            .map(|remote| remote.item)
            .filter(|item| item.fields.contains_key("subject"))
            .collect()
    }

    /// Files a stop of `task` as a self-healing fix that holds the task halted.
    async fn file_fix(&self, task: &str) -> Fix {
        let fields = BTreeMap::from([
            ("signature".to_string(), format!("stop-{task}")),
            ("reason".to_string(), format!("task {task} stopped")),
        ]);
        let task_id = task.to_string();
        let item = self
            .dispatcher
            .enqueue_linked(
                QUEUE,
                &bongos_work_model::new_id(),
                fields,
                None,
                "self-healing",
                move |item, _| {
                    item.before = vec![task_before(&task_id, true, &item.pushed)];
                    item.healing = Some(Healing {
                        depth: 1,
                        count: 1,
                        ..Healing::default()
                    });
                    Ok(())
                },
            )
            .await
            .unwrap();
        let name = bongos_pools_model::links::item_name(&item);
        put_halted_for(&self.remote, task, &name);
        Fix {
            id: item.id,
            name,
            task: task.to_string(),
        }
    }

    /// `store` takes item `id` in a new hosted run; the item taken and the run's id.
    async fn take(&self, store: &RemoteQueueStore, id: &str) -> (Item, String) {
        self.clock.advance(ATTEMPT_SECONDS);
        let run = self.runs.fetch_add(1, Ordering::SeqCst).to_string();
        store.set_hosted_run(Some(HostedRun {
            run_id: run.clone(),
            attempt: 1,
            url: format!("https://example.invalid/runs/{run}"),
        }));
        let wanted = id.to_string();
        let taken = store
            .take_where(QUEUE, ClaimBy::Lane("build-1".to_string()), &run, |item| {
                item.id == wanted
            })
            .await
            .unwrap()
            .unwrap_or_else(|| panic!("{id} is takeable"));
        (taken, run)
    }

    /// An attempt at `id` whose runner is lost; the dispatcher's pass gives it back.
    async fn runner_lost(&self, id: &str) {
        let (item, run) = self.take(&self.hosted, id).await;
        self.clock.advance(ATTEMPT_SECONDS);
        let why = format!(
            "{}: hosted run {run} ended with the item still claimed",
            class_word(EndClass::RunnerLost)
        );
        assert!(
            self.dispatcher
                .give_back_lost(
                    QUEUE,
                    item.seq,
                    OLD_ENGINE,
                    &run,
                    &why,
                    QueueLimits::default(),
                    MAX_ATTEMPTS,
                    &self.now(),
                )
                .await
                .unwrap()
        );
    }

    /// An attempt at `id` that ends with `facts`, counted and settled by the engine that ran it;
    /// what the attempt counted as.
    async fn ends_with(&self, id: &str, facts: AttemptFacts) -> AttemptKind {
        self.ends_with_then(id, facts, false).await
    }

    /// [`Replay::ends_with`], the engine stopping right after the settle's swap lands when
    /// `crash` is set, so nothing it writes after that swap is written.
    async fn ends_with_then(&self, id: &str, facts: AttemptFacts, crash: bool) -> AttemptKind {
        let (mut item, run) = self.take(&self.hosted, id).await;
        self.clock.advance(ATTEMPT_SECONDS);
        let rule = RepairRule::from_settings(&self.settings).unwrap();
        let (kind, bound) = rule.attempt_kind(&item, true, Some(&facts), None);
        assert_eq!(kind, bongos_pools_model::classify(Some(&facts), None));
        count_end(
            &mut item,
            &run,
            facts.detail.clone(),
            kind.clone(),
            QueueLimits::default(),
            MAX_ATTEMPTS,
            bound,
            OLD_ENGINE.to_string(),
            self.now(),
        );
        if crash {
            self.crash_after_next_swap();
        }
        assert!(self.hosted.settle(&item).await.unwrap());
        self.remote.set_unreachable(false);
        kind
    }

    /// `store` takes `fix` and its run ends done.
    async fn done(&self, store: &RemoteQueueStore, fix: &Fix) {
        self.done_then(store, fix, false).await
    }

    /// [`Replay::done`], the engine stopping right after the settle's swap lands when `crash` is
    /// set.
    async fn done_then(&self, store: &RemoteQueueStore, fix: &Fix, crash: bool) {
        let (taken, _) = self.take(store, &fix.id).await;
        self.clock.advance(ATTEMPT_SECONDS);
        let done = Item {
            state: ItemState::Done,
            claim: None,
            ended: Some(Ended {
                by: store.engine().as_str().to_string(),
                at: self.now(),
                why: "done".to_string(),
            }),
            ..taken
        };
        if crash {
            self.crash_after_next_swap();
        }
        assert!(store.settle(&done).await.unwrap());
        self.remote.set_unreachable(false);
    }

    async fn sweep_on(
        &self,
        store: &RemoteQueueStore,
        definitions: &DefinitionsAt,
        release: &str,
    ) -> Vec<String> {
        sweep(
            store,
            &decls(),
            Some(definitions),
            &self.settings,
            Some(release),
            self.clock.seconds(),
        )
        .await
        .unwrap()
    }

    /// Another engine's whole sweep, run while this engine's next swap is on its way; it writes
    /// the note lines `expected`.
    fn sweep_first(
        &self,
        other: RemoteQueueStore,
        definitions: DefinitionsAt,
        release: &str,
        expected: Vec<String>,
    ) {
        let settings = self.settings.clone();
        let release = release.to_string();
        let now = self.clock.seconds();
        self.remote.before_next_swap(move || {
            let swept = futures::FutureExt::now_or_never(sweep(
                &other,
                &decls(),
                Some(&definitions),
                &settings,
                Some(&release),
                now,
            ))
            .expect("the remote answers at once")
            .unwrap();
            assert_eq!(swept, expected, "the other engine's sweep");
        });
    }

    /// Fails the next swap, as a remote that drops one write would.
    fn fail_next_swap(&self) {
        self.remote.fail_next_swap();
    }

    /// Lets the next swap land and fails the one after it, as a crash between two writes.
    fn crash_after_next_swap(&self) {
        let remote = self.remote.clone();
        self.remote.before_next_swap(move || {
            let again = remote.clone();
            remote.before_next_swap(move || again.set_unreachable(true));
        });
    }
}

fn store(
    remote: &Arc<FakeRemote>,
    clock: &Clock,
    settings: &SelfHealing,
    name: &str,
    release: &str,
) -> RemoteQueueStore {
    let clock = clock.clone();
    let store = RemoteQueueStore::new(
        engine(name),
        remote.clone(),
        Arc::new(move || clock.seconds()),
        RetryPolicy::default(),
        Arc::new(InstantWaiter),
        600,
    )
    .with_release(Some(release.to_string()));
    store.set_repair(RepairRule::from_settings(settings), "p");
    store.set_definitions(Some(definitions()));
    store
}

/// The failed run: four fixes, each holding a task, whose attempts end with lost runners and a
/// missing binary until their repair chains are exhausted. Two fixes use up their attempts (the
/// missing binary once the run had a commit of its own), two reach the bound of environment
/// ends; each repair uses up its attempts and asks a person (its needs-you inbox item). Nothing
/// rounds on the old release.
async fn four_exhausted_fixes(replay: &Replay) -> Vec<Fix> {
    let mut fixes = Vec::new();
    let mut chain_ends = Vec::new();
    for task in ["build-api", "build-web", "test-api", "test-web"] {
        fixes.push(replay.file_fix(task).await);
    }
    for (index, fix) in fixes.iter().enumerate() {
        replay.runner_lost(&fix.id).await;
        let kind = replay.ends_with(&fix.id, missing_binary(false)).await;
        assert!(matches!(kind, AttemptKind::Environment(_)), "{kind:?}");
        if index % 2 == 0 {
            for _ in 0..MAX_ATTEMPTS {
                let kind = replay.ends_with(&fix.id, missing_binary(true)).await;
                assert_eq!(kind, AttemptKind::Verdict);
            }
        } else {
            replay.runner_lost(&fix.id).await;
            replay.ends_with(&fix.id, missing_binary(false)).await;
            replay.runner_lost(&fix.id).await;
        }
        let root = replay.item(&fix.id);
        assert_eq!(root.state, ItemState::Exhausted, "{}", fix.name);
        let expected = if index % 2 == 0 {
            (MAX_ATTEMPTS, ExhaustReason::Fix)
        } else {
            (0, ExhaustReason::Environment)
        };
        assert_eq!(
            (root.attempts, replay.retry(&fix.id).reason),
            expected,
            "{}",
            fix.name
        );

        let repair = replay.repair_of(&fix.id);
        replay.runner_lost(&repair.id).await;
        for _ in 0..MAX_ATTEMPTS {
            replay.ends_with(&repair.id, missing_binary(true)).await;
        }
        // The chain ends with the repair's last settle, at the clock's time now.
        chain_ends.push(replay.clock.seconds());
        let repair = replay.item(&repair.id);
        assert_eq!(
            (repair.state, repair.attempts),
            (ItemState::Exhausted, MAX_ATTEMPTS)
        );
        assert!(
            replay
                .remote
                .body(&needs_you_key(&repair.id).unwrap())
                .is_some(),
            "the exhausted repair asked a person"
        );
    }
    let first_delay = u64::from(replay.settings.retry_first_delay_minutes) * 60;
    for (fix, chain_end) in fixes.iter().zip(&chain_ends) {
        let retry = replay.retry(&fix.id);
        assert_eq!(retry.under, Some(under(OLD)), "{}", fix.name);
        assert_eq!((retry.rounds, retry.change_rounds), (0, 0));
        assert_eq!(
            retry.next_at,
            Some(chain_end + first_delay),
            "the first scheduled round is the first delay after the chain's end"
        );
        assert!(!retry.spent);
        assert_eq!(held_for(&replay.remote, &fix.task), Some(fix.name.clone()));
    }
    assert!(replay.record().needs_you.is_empty(), "every mark delivered");
    // The replay's premise: the failed run ends before its first scheduled round is due, so the
    // sweep below has no scheduled round to start.
    assert!(replay.clock.seconds() < chain_ends[0] + first_delay);
    assert_eq!(
        replay.record().items.len(),
        8,
        "four fixes and four repairs"
    );

    // The same release at the same definitions starts nothing, and writes nothing.
    let swaps = replay.remote.swaps();
    assert!(
        replay
            .sweep_on(&replay.dispatcher, &definitions(), OLD)
            .await
            .is_empty()
    );
    assert_eq!(replay.remote.swaps(), swaps);
    fixes
}

fn release_line(fix: &Fix) -> String {
    format!("retried {} after release {NEW}", fix.name)
}

/// Asserts every fix rounded once after [`NEW`] and its repair was closed, with its task still
/// held.
fn assert_rounded_once(replay: &Replay, fixes: &[Fix]) {
    for fix in fixes {
        let root = replay.item(&fix.id);
        assert_eq!(
            (root.state, root.attempts),
            (ItemState::Open, 0),
            "{}",
            fix.name
        );
        assert_eq!(root.healing.as_ref().unwrap().environment_count, 0);
        let retry = replay.retry(&fix.id);
        assert_eq!((retry.rounds, retry.change_rounds), (0, 1), "{}", fix.name);
        assert_eq!(retry.round_release.as_deref(), Some(NEW));
        assert_eq!(retry.tried, [under(NEW)], "{}", fix.name);
        assert!(
            matches!(&retry.retried, Some(Retried::Release { release, .. }) if release == NEW),
            "{:?}",
            retry.retried
        );
        let repair = replay.repair_of(&fix.id);
        assert_eq!(repair.state, ItemState::Closed, "{}", fix.name);
        assert_eq!(
            repair.ended.unwrap().why,
            format!("superseded by the round after release {NEW}")
        );
        assert_eq!(
            held_for(&replay.remote, &fix.task),
            Some(fix.name.clone()),
            "a round releases no task"
        );
    }
}

/// The rounds run on the newer release: the old engine takes none, the new one fixes each, and
/// each task is released by its fix's done settle.
async fn heal_on_the_new_release(replay: &Replay, fixes: &[Fix]) {
    let new = replay.engine_on(NEW_ENGINE, NEW);
    for fix in fixes {
        let wanted = fix.id.clone();
        assert!(
            replay
                .hosted
                .take_where(
                    QUEUE,
                    ClaimBy::Lane("build-1".to_string()),
                    "old-run",
                    |item| { item.id == wanted }
                )
                .await
                .unwrap()
                .is_none(),
            "the old release does not take a round of the new one"
        );
    }
    for fix in fixes {
        replay.done(&new, fix).await;
        assert!(released_by_fix(&replay.remote, &fix.task), "{}", fix.task);
    }
    assert_healed(replay, fixes);
    assert!(
        replay
            .sweep_on(&replay.dispatcher, &definitions(), NEW)
            .await
            .is_empty()
    );
    assert_inbox_cleared(replay, fixes);
    let swaps = replay.remote.swaps();
    assert!(
        replay
            .sweep_on(&replay.dispatcher, &definitions(), NEW)
            .await
            .is_empty()
    );
    assert_eq!(replay.remote.swaps(), swaps, "nothing more to round");
}

/// After the heal: no fix or repair left exhausted, open or claimed, no task held, each fix
/// rounded once; and what is still on the remote for a person.
///
/// The needs-you inbox item each exhausted repair wrote in the failed run
/// (`inbox/self-healing-<repair id>`) is still there right after the done settle: the next
/// dispatcher pass deletes it ([`assert_inbox_cleared`]). The record's `needs_you` marks are only
/// the delivery marks of those items, cleared once written.
fn assert_healed(replay: &Replay, fixes: &[Fix]) {
    for fix in fixes {
        let repair = replay.repair_of(&fix.id);
        assert!(
            replay
                .remote
                .body(&needs_you_key(&repair.id).unwrap())
                .is_some(),
            "the person asked about {} is still asked",
            fix.name
        );
        assert!(
            replay
                .remote
                .body(&needs_you_key(&fix.id).unwrap())
                .is_none(),
            "a fix below the repair depth asks nobody"
        );
    }
    assert_settled(replay, fixes);
}

/// What holds with or without the inbox items: every needs-you mark written, every item done or
/// closed with no holder, no task held, each fix rounded once.
fn assert_settled(replay: &Replay, fixes: &[Fix]) {
    let record = replay.record();
    assert!(record.needs_you.is_empty(), "every inbox item written");
    for remote in &record.items {
        assert!(
            matches!(remote.item.state, ItemState::Done | ItemState::Closed),
            "{:?}",
            remote.item
        );
        assert!(remote.holder.is_none());
    }
    for fix in fixes {
        assert_eq!(held_for(&replay.remote, &fix.task), None, "{}", fix.task);
        assert_eq!(replay.retry(&fix.id).change_rounds, 1, "{}", fix.name);
    }
}

/// After a dispatcher pass on the healed queue, the needs-you items filed for the healed fixes
/// and their repairs are gone.
fn assert_inbox_cleared(replay: &Replay, fixes: &[Fix]) {
    for fix in fixes {
        let repair = replay.repair_of(&fix.id);
        for id in [&repair.id, &fix.id] {
            assert!(
                replay.remote.body(&needs_you_key(id).unwrap()).is_none(),
                "the healed {} no longer asks anybody ({id})",
                fix.name
            );
        }
    }
}

#[gpui::test]
async fn four_fixes_lost_to_runners_and_a_missing_binary_heal_once_on_a_newer_release(
    _cx: &mut TestAppContext,
) {
    let replay = Replay::new();
    let fixes = four_exhausted_fixes(&replay).await;

    let lines = replay
        .sweep_on(&replay.dispatcher, &definitions(), NEW)
        .await;

    let expected: Vec<String> = fixes.iter().map(release_line).collect();
    assert_eq!(lines, expected);
    assert_rounded_once(&replay, &fixes);
    let swaps = replay.remote.swaps();
    assert!(
        replay
            .sweep_on(&replay.dispatcher, &definitions(), NEW)
            .await
            .is_empty()
    );
    assert_eq!(replay.remote.swaps(), swaps, "no second round");
    heal_on_the_new_release(&replay, &fixes).await;
}

#[gpui::test]
async fn a_failed_round_swap_on_the_newer_release_is_started_by_the_next_pass(
    _cx: &mut TestAppContext,
) {
    let replay = Replay::new();
    let fixes = four_exhausted_fixes(&replay).await;

    replay.fail_next_swap();
    let lines = replay
        .sweep_on(&replay.dispatcher, &definitions(), NEW)
        .await;

    let rest: Vec<String> = fixes[1..].iter().map(release_line).collect();
    assert_eq!(lines, rest, "the first round's swap failed");
    let first = replay.item(&fixes[0].id);
    assert_eq!(first.state, ItemState::Exhausted);
    assert_eq!(replay.retry(&fixes[0].id).change_rounds, 0);
    assert_eq!(replay.repair_of(&fixes[0].id).state, ItemState::Exhausted);

    replay.clock.advance(60);
    let lines = replay
        .sweep_on(&replay.dispatcher, &definitions(), NEW)
        .await;

    assert_eq!(lines, [release_line(&fixes[0])]);
    assert_rounded_once(&replay, &fixes);
    heal_on_the_new_release(&replay, &fixes).await;
}

/// After a crash between a fix's done swap and its task's release, the task stays held through
/// the other fixes' settles; the next dispatcher pass (a sweep) releases it.
#[gpui::test]
async fn a_crash_between_a_fix_done_and_its_task_release_is_released_by_the_next_pass(
    _cx: &mut TestAppContext,
) {
    let replay = Replay::new();
    let fixes = four_exhausted_fixes(&replay).await;
    let lines = replay
        .sweep_on(&replay.dispatcher, &definitions(), NEW)
        .await;
    assert_eq!(lines.len(), 4);
    let new = replay.engine_on(NEW_ENGINE, NEW);

    // The done settle lands; the engine stops before the task's release is written.
    replay.done_then(&new, &fixes[0], true).await;

    assert_eq!(replay.item(&fixes[0].id).state, ItemState::Done);
    assert_eq!(
        held_for(&replay.remote, &fixes[0].task),
        Some(fixes[0].name.clone()),
        "still held: only the release clears it"
    );

    // The other fixes' done settles release only their own tasks.
    for fix in &fixes[1..] {
        replay.done(&new, fix).await;
        assert!(released_by_fix(&replay.remote, &fix.task), "{}", fix.task);
    }
    assert_eq!(
        held_for(&replay.remote, &fixes[0].task),
        Some(fixes[0].name.clone()),
        "no settle releases a done fix's task but its own"
    );

    // A pass frees it and starts no round, and a second pass changes nothing.
    assert!(
        replay
            .sweep_on(&replay.dispatcher, &definitions(), NEW)
            .await
            .is_empty(),
        "a done fix starts no round"
    );
    assert!(released_by_fix(&replay.remote, &fixes[0].task));
    let swaps = replay.remote.swaps();
    assert!(
        replay
            .sweep_on(&replay.dispatcher, &definitions(), NEW)
            .await
            .is_empty()
    );
    assert_eq!(replay.remote.swaps(), swaps);
    assert_inbox_cleared(&replay, &fixes);
    assert_settled(&replay, &fixes);
}

#[gpui::test]
async fn two_engines_sweeping_at_once_on_the_newer_release_round_each_fix_once(
    _cx: &mut TestAppContext,
) {
    let replay = Replay::new();
    let fixes = four_exhausted_fixes(&replay).await;
    let lost = replay.remote.lost_swaps();

    replay.sweep_first(
        replay.engine_on("dispatcher-2", NEW),
        definitions(),
        NEW,
        fixes.iter().map(release_line).collect(),
    );
    let lines = replay
        .sweep_on(&replay.dispatcher, &definitions(), NEW)
        .await;

    assert!(lines.is_empty(), "the other engine started every round");
    assert_eq!(replay.remote.lost_swaps(), lost + 1);
    assert_rounded_once(&replay, &fixes);
    heal_on_the_new_release(&replay, &fixes).await;
}

/// A fix holding a task, whose runner is lost once and whose next run declares a diagnosis of
/// the definitions: it is parked, files no repair, and waits for a change.
async fn parked_fix(replay: &Replay) -> Fix {
    parked_fix_then(replay, false).await
}

/// [`parked_fix`], the engine stopping right after the park's swap when `crash` is set.
async fn parked_fix_then(replay: &Replay, crash: bool) -> Fix {
    let fix = replay.file_fix("deploy").await;
    replay.runner_lost(&fix.id).await;
    let kind = replay
        .ends_with_then(&fix.id, definitions_diagnosis(), crash)
        .await;
    assert_eq!(kind, AttemptKind::Diagnosis(Target::Definitions));
    let root = replay.item(&fix.id);
    assert_eq!((root.state, root.attempts), (ItemState::Exhausted, 0));
    let retry = replay.retry(&fix.id);
    assert_eq!(
        retry.reason,
        ExhaustReason::Diagnosis {
            target: Target::Definitions,
            filed: None,
        }
    );
    assert_eq!(retry.under, Some(under(OLD)));
    assert_eq!(retry.next_at, None, "a park waits for a change");
    assert_eq!(replay.record().items.len(), 1, "a park files no repair");
    assert_eq!(held_for(&replay.remote, &fix.task), Some(fix.name.clone()));
    assert_eq!(
        replay
            .remote
            .body(&needs_you_key(&fix.id).unwrap())
            .is_some(),
        !crash,
        "the park asks a person once its settle gets past the swap"
    );
    fix
}

fn filed_line(fix: &Fix, filed: &str) -> String {
    format!("filed the diagnosis of {} as {filed}", fix.name)
}

/// Asserts the parked `fix` filed exactly one item, which its record names; that item's name.
fn assert_filed_once(replay: &Replay, fix: &Fix) -> String {
    let filed = replay.diagnoses();
    assert_eq!(filed.len(), 1, "exactly one item");
    assert_eq!(filed[0].fields["subject"], fix.id);
    assert_eq!(filed[0].fields["target"], "definitions");
    let name = bongos_pools_model::links::item_name(&filed[0]);
    assert_eq!(
        replay.retry(&fix.id).reason,
        ExhaustReason::Diagnosis {
            target: Target::Definitions,
            filed: Some(name.clone()),
        }
    );
    assert_eq!(replay.item(&fix.id).state, ItemState::Exhausted);
    name
}

fn definitions_line(fix: &Fix) -> String {
    format!("retried {} after definitions 5eed5ee", fix.name)
}

/// Asserts the changed tree rounded the parked `fix` once, with nothing filed again and its task
/// still held; then the fix is done and its task released.
///
/// The park asked a person (`inbox/self-healing-<fix id>`); that inbox item is still there right
/// after the done settle, and the next dispatcher pass deletes it.
async fn released_by_the_tree_change(replay: &Replay, fix: &Fix) {
    let root = replay.item(&fix.id);
    assert_eq!((root.state, root.attempts), (ItemState::Open, 0));
    let retry = replay.retry(&fix.id);
    assert_eq!((retry.rounds, retry.change_rounds), (0, 1));
    assert_eq!(retry.round_release.as_deref(), Some(OLD));
    assert!(
        matches!(&retry.retried, Some(Retried::Definitions { tree, .. }) if *tree == changed().tree),
        "{:?}",
        retry.retried
    );
    assert_eq!(replay.diagnoses().len(), 1, "nothing filed again");
    assert_eq!(held_for(&replay.remote, &fix.task), Some(fix.name.clone()));

    let swaps = replay.remote.swaps();
    assert!(
        replay
            .sweep_on(&replay.dispatcher, &changed(), OLD)
            .await
            .is_empty()
    );
    assert_eq!(replay.remote.swaps(), swaps, "no second round");

    replay.done(&replay.hosted, fix).await;
    assert!(released_by_fix(&replay.remote, &fix.task));
    assert_eq!(replay.item(&fix.id).state, ItemState::Done);
    let record = replay.record();
    assert!(record.needs_you.is_empty(), "the park's inbox item written");
    assert!(record.items.iter().all(|remote| remote.holder.is_none()));
    assert_eq!(held_for(&replay.remote, &fix.task), None);
    assert!(
        replay
            .remote
            .body(&needs_you_key(&fix.id).unwrap())
            .is_some(),
        "the person asked about the park is still asked until the next pass"
    );
    assert!(
        replay
            .sweep_on(&replay.dispatcher, &changed(), OLD)
            .await
            .is_empty()
    );
    assert!(
        replay
            .remote
            .body(&needs_you_key(&fix.id).unwrap())
            .is_none(),
        "the next pass deletes the park's inbox item"
    );
}

#[gpui::test]
async fn a_definitions_diagnosis_parks_the_fix_files_one_item_and_a_tree_change_releases_it(
    _cx: &mut TestAppContext,
) {
    let replay = Replay::new();
    let fix = parked_fix(&replay).await;

    let lines = replay
        .sweep_on(&replay.dispatcher, &definitions(), OLD)
        .await;

    let filed = assert_filed_once(&replay, &fix);
    assert_eq!(lines, [filed_line(&fix, &filed)]);
    let swaps = replay.remote.swaps();
    assert!(
        replay
            .sweep_on(&replay.dispatcher, &definitions(), OLD)
            .await
            .is_empty()
    );
    assert_eq!(replay.remote.swaps(), swaps, "filed once");

    replay.clock.advance(3_600);
    let lines = replay.sweep_on(&replay.dispatcher, &changed(), OLD).await;

    assert_eq!(lines, [definitions_line(&fix)]);
    released_by_the_tree_change(&replay, &fix).await;
}

#[gpui::test]
async fn a_failed_filing_swap_of_a_parked_fix_files_once_on_the_next_pass(
    _cx: &mut TestAppContext,
) {
    let replay = Replay::new();
    let fix = parked_fix(&replay).await;

    replay.fail_next_swap();
    let lines = replay
        .sweep_on(&replay.dispatcher, &definitions(), OLD)
        .await;

    assert!(lines.is_empty(), "the push failed: {lines:?}");
    assert!(replay.diagnoses().is_empty());
    assert_eq!(
        replay.retry(&fix.id).reason,
        ExhaustReason::Diagnosis {
            target: Target::Definitions,
            filed: None,
        }
    );

    replay.clock.advance(60);
    let lines = replay
        .sweep_on(&replay.dispatcher, &definitions(), OLD)
        .await;

    let filed = assert_filed_once(&replay, &fix);
    assert_eq!(lines, [filed_line(&fix, &filed)]);

    // A failed swap of the round after the tree change is started by the next pass too.
    replay.fail_next_swap();
    assert!(
        replay
            .sweep_on(&replay.dispatcher, &changed(), OLD)
            .await
            .is_empty()
    );
    assert_eq!(replay.item(&fix.id).state, ItemState::Exhausted);
    replay.clock.advance(60);
    assert_eq!(
        replay.sweep_on(&replay.dispatcher, &changed(), OLD).await,
        [definitions_line(&fix)]
    );
    released_by_the_tree_change(&replay, &fix).await;
}

#[gpui::test]
async fn a_pass_stopped_between_the_park_and_the_filing_files_exactly_one_item_later(
    _cx: &mut TestAppContext,
) {
    let replay = Replay::new();
    // The park's swap lands; the engine stops before anything after it is written.
    let fix = parked_fix_then(&replay, true).await;
    assert_eq!(
        replay.record().needs_you,
        std::slice::from_ref(&fix.id),
        "the park's swap landed, its later write did not"
    );

    // The push lands; the pass stops before its `filed` mark is written.
    replay.crash_after_next_swap();
    assert!(
        replay
            .sweep_on(&replay.dispatcher, &definitions(), OLD)
            .await
            .is_empty()
    );
    replay.remote.set_unreachable(false);
    assert_eq!(replay.diagnoses().len(), 1, "the push landed");
    assert_eq!(
        replay.retry(&fix.id).reason,
        ExhaustReason::Diagnosis {
            target: Target::Definitions,
            filed: None,
        },
        "nothing recorded as filed"
    );

    // A later pass finishes it: the push folds into the same item, then the mark is written.
    replay.clock.advance(60);
    let lines = replay
        .sweep_on(&replay.dispatcher, &definitions(), OLD)
        .await;

    let filed = assert_filed_once(&replay, &fix);
    assert_eq!(lines, [filed_line(&fix, &filed)]);
    let swaps = replay.remote.swaps();
    assert!(
        replay
            .sweep_on(&replay.dispatcher, &definitions(), OLD)
            .await
            .is_empty()
    );
    assert_eq!(replay.remote.swaps(), swaps, "finished: nothing written");

    replay.clock.advance(3_600);
    assert_eq!(
        replay.sweep_on(&replay.dispatcher, &changed(), OLD).await,
        [definitions_line(&fix)]
    );
    // The sweeps never deliver the park's mark: it is still owed, and nobody was asked yet.
    assert_eq!(replay.record().needs_you, std::slice::from_ref(&fix.id));
    assert!(
        replay
            .remote
            .body(&needs_you_key(&fix.id).unwrap())
            .is_none()
    );
    // The fix's done settle after the heal delivers it: a person is asked about a fix already
    // healed. A known gap, asserted as what happens, not as wanted.
    released_by_the_tree_change(&replay, &fix).await;
}

#[gpui::test]
async fn two_engines_sweeping_a_parked_fix_at_once_file_one_item_and_round_once(
    _cx: &mut TestAppContext,
) {
    let replay = Replay::new();
    let fix = parked_fix(&replay).await;
    let lost = replay.remote.lost_swaps();

    // Both engines file: the other records it first, this one's push folds into the same item.
    let next = format!("{QUEUE}#{}", replay.record().sequence + 1);
    replay.sweep_first(
        replay.engine_on("dispatcher-2", OLD),
        definitions(),
        OLD,
        vec![filed_line(&fix, &next)],
    );
    let lines = replay
        .sweep_on(&replay.dispatcher, &definitions(), OLD)
        .await;

    assert!(lines.is_empty(), "the other engine filed it: {lines:?}");
    assert_eq!(replay.remote.lost_swaps(), lost + 1);
    assert_eq!(assert_filed_once(&replay, &fix), next);
    assert_eq!(
        replay.diagnoses()[0].healing.as_ref().unwrap().count,
        2,
        "the second push folded into the first"
    );

    // Both engines see the tree change: one swap starts the round, the other finds it open.
    replay.clock.advance(3_600);
    replay.sweep_first(
        replay.engine_on("dispatcher-2", OLD),
        changed(),
        OLD,
        vec![definitions_line(&fix)],
    );
    let lines = replay.sweep_on(&replay.dispatcher, &changed(), OLD).await;

    assert!(lines.is_empty(), "the other engine started the round");
    assert_eq!(replay.remote.lost_swaps(), lost + 2);
    released_by_the_tree_change(&replay, &fix).await;
}
