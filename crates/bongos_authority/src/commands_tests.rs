use std::sync::Arc;

use anyhow::Result;
use bongos_project_repo::StateError;
use bongos_project_repo_model::authority::{EngineId, LockRecord, UnixSeconds};
use futures::executor::block_on;
use futures::future::BoxFuture;
use parking_lot::Mutex;

use crate::commands::{
    Broke, Direction, Executed, HandoffReport, Handoffs, LockSource, Prepared, break_confirmed,
    execute, lock_label, no_locks_text, offered, prepare, refusal_text,
};
use crate::handoff::{HandoffRefused, HandoffStep};
use crate::locks::LockView;

/// The test clock's `now`; fixture times are offsets from it.
const NOW: UnixSeconds = 1_000_000;
const EXPIRY: u64 = 600;

/// A handoff that records what it was asked to write and answers what the test set.
struct FakeHandoffs {
    system: &'static str,
    answer: Mutex<Option<Result<HandoffReport, HandoffRefused>>>,
    /// The runs that were not a dry run: the writes.
    writes: Arc<Mutex<Vec<&'static str>>>,
    plans: Arc<Mutex<usize>>,
}

impl FakeHandoffs {
    fn new(system: &'static str, direction: Direction) -> Self {
        FakeHandoffs {
            system,
            answer: Mutex::new(Some(Ok(report(direction)))),
            writes: Default::default(),
            plans: Default::default(),
        }
    }

    fn refusing(system: &'static str, refused: HandoffRefused) -> Self {
        let fake = FakeHandoffs::new(system, Direction::ToGithub);
        *fake.answer.lock() = Some(Err(refused));
        fake
    }
}

fn report(direction: Direction) -> HandoffReport {
    HandoffReport {
        direction,
        current: 4,
        target: 5,
        remote: "origin".to_string(),
        steps: vec![
            HandoffStep::RefuseWhileWorkRuns,
            HandoffStep::TakeLock,
            HandoffStep::PushMain,
            HandoffStep::Release,
        ],
        records: 3,
        claims: 2,
        not_moved: vec!["lanes.toml: lane records stay here".to_string()],
        resume: None,
        landed: None,
    }
}

impl Handoffs for FakeHandoffs {
    fn system(&self) -> String {
        self.system.to_string()
    }

    fn hand_over(&self, dry_run: bool) -> BoxFuture<'static, Result<HandoffReport>> {
        if dry_run {
            *self.plans.lock() += 1;
        } else {
            self.writes.lock().push("hand over");
        }
        let answer = self.answer.lock().clone().unwrap();
        Box::pin(async move { answer.map_err(Into::into) })
    }
}

fn engine(name: &str) -> EngineId {
    EngineId::new(name).unwrap()
}

/// A lock seen `age` seconds before `NOW`, holding for `purpose`.
fn view(name: &str, holder: &str, age: u64) -> LockView {
    LockView {
        name: name.to_string(),
        record: LockRecord {
            holder: engine(holder),
            purpose: format!("{name} work"),
            taken_at: NOW - age - 5,
            expiry_seconds: EXPIRY,
        },
        commit: format!("commit-{name}"),
        first_seen: NOW - age,
        age_seconds: age,
        expired: age >= EXPIRY,
    }
}

struct FakeLocks {
    views: Vec<LockView>,
    /// What `break_lock` answers.
    answer: Mutex<Result<(), StateError>>,
    broken: Arc<Mutex<Vec<(String, LockRecord)>>>,
}

impl FakeLocks {
    fn new(views: Vec<LockView>) -> Self {
        FakeLocks {
            views,
            answer: Mutex::new(Ok(())),
            broken: Default::default(),
        }
    }
}

impl LockSource for FakeLocks {
    fn views(&self) -> BoxFuture<'static, Result<Vec<LockView>, StateError>> {
        let views = self.views.clone();
        Box::pin(async move { Ok(views) })
    }

    fn break_lock(
        &self,
        name: &str,
        seen: &LockRecord,
    ) -> BoxFuture<'static, Result<(), StateError>> {
        self.broken.lock().push((name.to_string(), seen.clone()));
        let answer = self.answer.lock().clone();
        Box::pin(async move { answer })
    }
}

#[test]
fn a_dry_run_writes_nothing_and_says_so() {
    let handoffs = FakeHandoffs::new("local", Direction::ToGithub);
    let prepared = block_on(prepare(&handoffs, true));
    let Prepared::DryRun(text) = prepared else {
        panic!("not a dry run: {prepared:?}");
    };
    assert!(handoffs.writes.lock().is_empty());
    assert_eq!(*handoffs.plans.lock(), 1);
    assert!(text.starts_with("Dry run: nothing was written"), "{text}");
    assert!(
        text.contains("from local to github (handoff 4 to 5)"),
        "{text}"
    );
    assert!(text.contains("Task claims ceded: 2"), "{text}");
    assert!(text.contains("Not carried over: lanes.toml"), "{text}");
}

#[test]
fn nothing_is_written_until_the_plan_is_confirmed() {
    let handoffs = FakeHandoffs::new("local", Direction::ToGithub);
    let prepared = block_on(prepare(&handoffs, false));
    assert!(matches!(
        prepared,
        Prepared::Confirm {
            direction: Direction::ToGithub,
            ..
        }
    ));
    assert!(handoffs.writes.lock().is_empty());

    assert_eq!(block_on(execute(&handoffs, false)), Executed::Declined);
    assert!(handoffs.writes.lock().is_empty());

    let Executed::Done(text) = block_on(execute(&handoffs, true)) else {
        panic!("not done");
    };
    assert_eq!(handoffs.writes.lock().len(), 1);
    assert!(text.contains("done: push main to the remote"), "{text}");
    assert!(
        text.ends_with("Authority is now github (handoff 5)"),
        "{text}"
    );
}

#[test]
fn the_other_direction_is_offered_under_github() {
    let handoffs = FakeHandoffs::new("github", Direction::ToLocal);
    let Prepared::Confirm { plan, direction } = block_on(prepare(&handoffs, false)) else {
        panic!("not a plan");
    };
    assert_eq!(direction, Direction::ToLocal);
    assert!(plan.contains("from github to local"), "{plan}");
    let Executed::Done(text) = block_on(execute(&handoffs, true)) else {
        panic!("not done");
    };
    assert!(
        text.ends_with("Authority is now local (handoff 5)"),
        "{text}"
    );
}

#[test]
fn a_refusal_names_the_lanes_and_where_they_run() {
    let handoffs = FakeHandoffs::refusing(
        "local",
        HandoffRefused::WorkRunning {
            activity: vec![
                "lane build-1 on laptop".to_string(),
                "lane review-2 on server".to_string(),
            ],
        },
    );
    let Prepared::Stopped(text) = block_on(prepare(&handoffs, false)) else {
        panic!("not stopped");
    };
    assert!(text.contains("lane build-1 on laptop"), "{text}");
    assert!(text.contains("lane review-2 on server"), "{text}");
    assert!(handoffs.writes.lock().is_empty());
    // A dry run is refused the same way.
    let Prepared::Stopped(dry) = block_on(prepare(&handoffs, true)) else {
        panic!("not stopped");
    };
    assert_eq!(dry, text);
}

#[test]
fn other_refusals_are_told_in_words() {
    let held = anyhow::Error::from(HandoffRefused::LockHeld {
        holder: engine("server"),
        age_seconds: 90,
    });
    let text = refusal_text(&held);
    assert!(
        text.contains("engine server") && text.contains("90 s old"),
        "{text}"
    );
    let busy = anyhow::Error::from(HandoffRefused::InProgress);
    assert!(refusal_text(&busy).contains("handed over to that remote already"));
    let other = anyhow::anyhow!("the remote cannot be reached");
    assert_eq!(
        refusal_text(&other),
        "Hand over authority: the remote cannot be reached"
    );
}

#[test]
fn a_system_with_no_handoff_is_stopped() {
    let handoffs = FakeHandoffs::new("elsewhere", Direction::ToGithub);
    assert!(matches!(
        block_on(prepare(&handoffs, false)),
        Prepared::Stopped(_)
    ));
    assert_eq!(*handoffs.plans.lock(), 0);
}

#[test]
fn a_failed_run_says_to_run_it_again() {
    let handoffs = FakeHandoffs::new("local", Direction::ToGithub);
    *handoffs.answer.lock() = Some(Err(HandoffRefused::InProgress));
    let Executed::Stopped(text) = block_on(execute(&handoffs, true)) else {
        panic!("not stopped");
    };
    assert!(text.contains("Run the command again"), "{text}");
}

fn mixed_locks() -> Vec<LockView> {
    vec![
        view("landing", "laptop", 30),
        view("release", "server", EXPIRY + 60),
        view("handoff", "desktop", EXPIRY),
    ]
}

#[test]
fn without_a_prefix_argument_only_expired_locks_are_offered() {
    let names = |all| -> Vec<String> {
        offered(mixed_locks(), all)
            .into_iter()
            .map(|view| view.name)
            .collect()
    };
    assert_eq!(names(false), vec!["release", "handoff"]);
    assert_eq!(names(true), vec!["landing", "release", "handoff"]);
}

#[test]
fn a_lock_row_has_holder_age_and_expiry() {
    let live = lock_label(&view("landing", "laptop", 90));
    assert_eq!(
        live,
        "landing: held by laptop for landing work, 1m old, expires in 8m"
    );
    let gone = lock_label(&view("release", "server", EXPIRY + 3600));
    assert!(
        gone.contains("held by server") && gone.contains("1h old") && gone.ends_with("expired"),
        "{gone}"
    );
    assert!(no_locks_text(false, 2).contains("prefix argument"));
    assert_eq!(no_locks_text(true, 0), "No locks are held");
}

#[test]
fn nothing_breaks_without_confirmation() {
    let locks = FakeLocks::new(mixed_locks());
    let release = view("release", "server", EXPIRY + 60);
    assert_eq!(
        block_on(break_confirmed(&locks, &release, false)),
        Broke::Declined
    );
    assert!(locks.broken.lock().is_empty());

    let broke = block_on(break_confirmed(&locks, &release, true));
    assert!(
        matches!(&broke, Broke::Broken(text) if text.contains("release")),
        "{broke:?}"
    );
    // The record the person saw is what is handed to break.
    let broken = locks.broken.lock();
    assert_eq!(broken.len(), 1);
    assert_eq!(broken[0], ("release".to_string(), release.record.clone()));
}

#[test]
fn a_lock_renewed_meanwhile_is_reported_not_broken() {
    let locks = FakeLocks::new(mixed_locks());
    *locks.answer.lock() = Err(StateError::Contention { attempts: 1 });
    let release = view("release", "server", EXPIRY + 60);
    let broke = block_on(break_confirmed(&locks, &release, true));
    assert!(
        matches!(&broke, Broke::Contention(text) if text.contains("nothing was broken")),
        "{broke:?}"
    );
}

#[test]
fn another_failure_to_break_is_reported() {
    let locks = FakeLocks::new(Vec::new());
    *locks.answer.lock() = Err(StateError::Denied("no".to_string()));
    let release = view("release", "server", EXPIRY + 60);
    assert!(matches!(
        block_on(break_confirmed(&locks, &release, true)),
        Broke::Failed(_)
    ));
}
