//! Push triggers over real local bare git repositories (each test has its own temporary
//! directory, asked through `ls-remote` by path) and the trigger bench. Nothing sleeps and no
//! clock is read: the tips are the commits' own ids.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use bongos_project_repo::GithubLanesSettings;
use bongos_project_repo_model::authority::RetryPolicy;
use bongos_workflow::RunStatus;
use bongos_workflow_model::InputValue;
use gpui::TestAppContext;
use settings::{Settings as _, SettingsStore};
use tempfile::TempDir;

use crate::remote_test_support::{Clock, FakeRemote, InstantWaiter, engine};
use crate::remote_triggers::{RemoteTriggerMarks, TipOutcome, TriggerMark, trigger_key};
use crate::trigger_push::{PushRemote, PushToken, ls_remote_tip};
use crate::triggers::FireWith;
use crate::triggers_tests::{Bench, base, entry, file, hours};
use crate::{DEFAULT_LOCK_EXPIRY_SECONDS, FireOutcome, Firing, TriggerRecord};

const TRIGGER: &str = "deploy";

/// A bare repository `origin.git` with a work clone that pushes to it.
struct Origin {
    _dir: TempDir,
    base: PathBuf,
    count: u32,
}

impl Origin {
    fn new() -> Origin {
        let dir = TempDir::new().unwrap();
        let base = std::fs::canonicalize(dir.path()).unwrap();
        std::fs::create_dir_all(base.join("home")).unwrap();
        std::fs::create_dir_all(base.join("state")).unwrap();
        let origin = Origin {
            _dir: dir,
            base,
            count: 0,
        };
        origin.git(&origin.base, &["init", "--bare", "--quiet", "origin.git"]);
        origin.git(
            &origin.base.join("origin.git"),
            &["config", "receive.denyDeleteCurrent", "ignore"],
        );
        origin.git(&origin.base, &["init", "--quiet", "work"]);
        origin.git(&origin.work(), &["remote", "add", "origin", &origin.url()]);
        origin
    }

    fn work(&self) -> PathBuf {
        self.base.join("work")
    }

    fn url(&self) -> String {
        self.base.join("origin.git").display().to_string()
    }

    fn envs(&self) -> [(&'static str, PathBuf); 3] {
        [
            ("GIT_CONFIG_NOSYSTEM", PathBuf::from("1")),
            ("GIT_CONFIG_GLOBAL", PathBuf::from("/dev/null")),
            ("HOME", self.base.join("home")),
        ]
    }

    /// Runs real git, isolated from the user's and system's configuration; its trimmed output.
    fn git(&self, directory: &Path, args: &[&str]) -> String {
        let mut command = util::command::new_command("git");
        for name in ["GIT_DIR", "GIT_WORK_TREE", "GIT_INDEX_FILE"] {
            command.env_remove(name);
        }
        command.current_dir(directory).args([
            "-c",
            "user.name=test",
            "-c",
            "user.email=test@localhost",
            "-c",
            "init.defaultBranch=main",
            "-c",
            "commit.gpgsign=false",
        ]);
        for (key, value) in self.envs() {
            command.env(key, value);
        }
        let output = smol::block_on(command.args(args).output()).unwrap();
        assert!(
            output.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).trim().to_string()
    }

    /// A new commit on `main`, pushed; its id, the branch's new tip.
    fn push_commit(&mut self) -> String {
        self.count += 1;
        std::fs::write(self.work().join("file.txt"), format!("{}\n", self.count)).unwrap();
        self.git(&self.work(), &["add", "file.txt"]);
        self.git(&self.work(), &["commit", "--quiet", "-m", "change"]);
        self.git(
            &self.work(),
            &["push", "--quiet", "origin", "HEAD:refs/heads/main"],
        );
        self.git(&self.work(), &["rev-parse", "HEAD"])
    }

    fn delete_branch(&self) {
        self.git(
            &self.work(),
            &["push", "--quiet", "origin", ":refs/heads/main"],
        );
    }

    fn remote(&self) -> PushRemote {
        PushRemote {
            url: self.url(),
            git_dir: self.base.join("state"),
            token: None,
            credential_helper: None,
            envs: self
                .envs()
                .into_iter()
                .map(|(key, value)| (key.into(), value.into_os_string()))
                .collect(),
        }
    }
}

fn pusher() -> String {
    file(&[entry(
        TRIGGER,
        "{ push = { repository = \"app\", branch = \"main\" } }",
        "{ workflow = \"check\", inputs = { sha = \"push.sha\" } }",
        "",
    )])
}

fn enable(on: bool, cx: &mut TestAppContext) {
    cx.update(|cx| {
        let store = SettingsStore::test(cx);
        cx.set_global(store);
        GithubLanesSettings::register(cx);
        GithubLanesSettings::override_global(
            GithubLanesSettings {
                enabled: on,
                pr_poll_seconds: 120,
                status_refresh_seconds: 60,
                fan_out: false,
                job_budget: false,
                fan_out_checks: false,
                run_reporting: false,
                warm_setup: false,
                cache_limits: false,
                setup: Default::default(),
            },
            cx,
        );
    });
}

/// A bench with the push trigger over `origin`, `github_lanes.enabled` on.
fn bench_over(origin: &Origin, cx: &mut TestAppContext) -> Bench {
    cx.executor().allow_parking();
    enable(true, cx);
    let bench = Bench::new("p", &pusher(), cx);
    bench
        .host
        .push_remotes
        .borrow_mut()
        .insert("app".to_string(), origin.remote());
    bench
}

async fn sweep(bench: &Bench, cx: &mut TestAppContext) {
    let task = cx.update(|cx| bench.triggers.sweep_pushes(cx));
    task.await;
    cx.run_until_parked();
}

/// Ends every run the engine started, so the trigger is not busy.
fn end_runs(bench: &Bench) {
    for run in bench.engine.started() {
        bench.engine.set(&run, RunStatus::Succeeded);
    }
}

fn marks(remote: &Arc<FakeRemote>, name: &str) -> Arc<RemoteTriggerMarks> {
    marks_at(remote, name, &Clock::new())
}

/// The marks of engine `name` with `clock` as its clock.
fn marks_at(remote: &Arc<FakeRemote>, name: &str, clock: &Clock) -> Arc<RemoteTriggerMarks> {
    let clock = clock.clone();
    Arc::new(RemoteTriggerMarks::new(
        engine(name),
        remote.clone(),
        Arc::new(move || clock.seconds()),
        RetryPolicy::default(),
        Arc::new(InstantWaiter),
    ))
}

fn mark_of(remote: &FakeRemote) -> TriggerMark {
    toml::from_str(&remote.body(&trigger_key(TRIGGER).unwrap()).unwrap()).unwrap()
}

fn sha_of(bench: &Bench, request: usize) -> String {
    match bench.engine.requests()[request].overrides.get("sha") {
        Some(InputValue::Text(text)) => text.clone(),
        other => panic!("the sha input is {other:?}"),
    }
}

// Invariant: first use. With no mark the tip is recorded and nothing fires, however many sweeps.
#[gpui::test]
async fn the_first_sweep_records_the_tip_and_fires_nothing(cx: &mut TestAppContext) {
    let mut origin = Origin::new();
    let first = origin.push_commit();
    let bench = bench_over(&origin, cx);

    sweep(&bench, cx).await;

    let record = bench.record(TRIGGER);
    assert_eq!(record.last_tip, Some(first.clone()));
    assert!(record.history.is_empty());
    assert_eq!(record.firing, None);
    assert!(bench.engine.requests().is_empty());
    sweep(&bench, cx).await;
    assert!(bench.engine.requests().is_empty());
    assert_eq!(bench.record(TRIGGER).last_tip, Some(first));
}

// Invariant: a new tip fires once, with the tip as `push.sha`; a second sweep does not fire.
// Under local authority (no remote mark) it is the local sweep that fires it.
#[gpui::test]
async fn a_new_tip_fires_once_with_its_sha_under_local_authority(cx: &mut TestAppContext) {
    let mut origin = Origin::new();
    origin.push_commit();
    let bench = bench_over(&origin, cx);
    sweep(&bench, cx).await;

    let tip = origin.push_commit();
    sweep(&bench, cx).await;

    assert_eq!(bench.engine.requests().len(), 1);
    assert_eq!(sha_of(&bench, 0), tip);
    let record = bench.record(TRIGGER);
    assert_eq!(record.last_tip, Some(tip.clone()));
    assert_eq!(record.firing, None);
    assert_eq!(record.history.len(), 1);
    assert_eq!(record.history[0].key, Some(format!("push {tip}")));

    sweep(&bench, cx).await;
    sweep(&bench, cx).await;
    assert_eq!(bench.engine.requests().len(), 1, "the same tip fires once");

    end_runs(&bench);
    let next = origin.push_commit();
    sweep(&bench, cx).await;
    assert_eq!(bench.engine.requests().len(), 2);
    assert_eq!(sha_of(&bench, 1), next);
    assert_eq!(bench.record(TRIGGER).last_tip, Some(next));
}

// Everything is off while `github_lanes.enabled` is off: the trigger is declared and parsed, but
// the remote is never asked and nothing is recorded or fired.
#[gpui::test]
async fn nothing_is_evaluated_while_the_setting_is_off(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let mut origin = Origin::new();
    origin.push_commit();

    // No settings at all.
    let bench = Bench::new("p", &pusher(), cx);
    bench
        .host
        .push_remotes
        .borrow_mut()
        .insert("app".to_string(), origin.remote());
    assert_eq!(bench.triggers.decls().len(), 1);
    sweep(&bench, cx).await;
    origin.push_commit();
    sweep(&bench, cx).await;
    assert_eq!(bench.host.push_asked.get(), 0);
    assert_eq!(bench.record(TRIGGER), TriggerRecord::default());
    assert!(bench.engine.requests().is_empty());

    // The setting is there and off.
    enable(false, cx);
    sweep(&bench, cx).await;
    assert_eq!(bench.host.push_asked.get(), 0);
    assert_eq!(bench.record(TRIGGER), TriggerRecord::default());
    assert!(bench.engine.requests().is_empty());

    // Turned on, the first sweep records the tip.
    enable(true, cx);
    sweep(&bench, cx).await;
    assert_eq!(bench.host.push_asked.get(), 1);
    assert!(bench.record(TRIGGER).last_tip.is_some());
}

// Invariant: a failed `ls-remote` fires nothing and changes no mark, local or remote; the next
// sweep that reaches the remote fires the new tip once.
#[gpui::test]
async fn a_failed_ls_remote_fires_nothing_and_moves_no_mark(cx: &mut TestAppContext) {
    let mut origin = Origin::new();
    origin.push_commit();
    let bench = bench_over(&origin, cx);
    let remote = Arc::new(FakeRemote::default());
    bench.triggers.set_remote_marks(marks(&remote, "desk"));
    sweep(&bench, cx).await;
    let tip = origin.push_commit();

    let record = bench.record(TRIGGER);
    let mark = remote.body(&trigger_key(TRIGGER).unwrap());
    let swaps = remote.swaps();
    let reachable = origin.url();
    bench
        .host
        .push_remotes
        .borrow_mut()
        .get_mut("app")
        .unwrap()
        .url = origin.base.join("gone.git").display().to_string();
    for _ in 0..2 {
        sweep(&bench, cx).await;
    }
    assert_eq!(bench.record(TRIGGER), record);
    assert_eq!(remote.body(&trigger_key(TRIGGER).unwrap()), mark);
    assert_eq!(remote.swaps(), swaps);
    assert!(bench.engine.requests().is_empty());

    // The remote answers but the authority does not: the swap fails, so nothing fires and the
    // local record keeps its tip.
    bench
        .host
        .push_remotes
        .borrow_mut()
        .get_mut("app")
        .unwrap()
        .url = reachable;
    remote.set_unreachable(true);
    sweep(&bench, cx).await;
    assert_eq!(bench.record(TRIGGER), record);
    assert_eq!(remote.body(&trigger_key(TRIGGER).unwrap()), mark);
    assert!(bench.engine.requests().is_empty());

    remote.set_unreachable(false);
    sweep(&bench, cx).await;
    assert_eq!(bench.engine.requests().len(), 1);
    assert_eq!(sha_of(&bench, 0), tip);
    assert_eq!(mark_of(&remote).tip, Some(tip));
}

// Invariant: crash between two writes. The claim writes the record's tip with the firing marker in
// one transaction: a writer that died after it left both, and the hand-back of the marker takes
// back the tip it replaced (never clearing the mark), so the next sweep fires the tip.
#[gpui::test]
async fn the_tip_moves_in_the_claim_and_is_handed_back_with_it(cx: &mut TestAppContext) {
    let mut origin = Origin::new();
    let first = origin.push_commit();
    let bench = bench_over(&origin, cx);
    sweep(&bench, cx).await;
    let tip = origin.push_commit();

    let with = FireWith {
        tip: Some(tip.clone()),
        ..FireWith::default()
    };
    let key = format!("push {tip}");
    cx.update(|cx| {
        let outcome = bench
            .triggers
            .fire_with(TRIGGER, Firing::Event { key }, with, cx);
        assert!(
            matches!(outcome, FireOutcome::Claimed { .. }),
            "{outcome:?}"
        );
        drop(bench.triggers.starts().take_all());
    });
    cx.run_until_parked();
    let record = bench.record(TRIGGER);
    let marker = record.firing.clone().expect("the claim's marker is left");
    assert_eq!(record.last_tip, Some(tip.clone()));
    assert_eq!(marker.tip, Some(tip.clone()));
    assert_eq!(marker.previous_tip, Some(first.clone()));

    // The same tip again, while the marker stands: a duplicate, nothing else is written.
    sweep(&bench, cx).await;
    assert_eq!(bench.record(TRIGGER), record);

    // The writer's successor finds no run for the marker and hands the claim back.
    let settled = cx.update(|cx| bench.triggers.settle_markers(cx));
    assert_eq!(settled.handed_back, vec![TRIGGER.to_string()]);
    let record = bench.record(TRIGGER);
    assert_eq!(record.firing, None);
    assert_eq!(
        record.last_tip,
        Some(first),
        "the mark is the last tip fired for"
    );
    assert!(bench.engine.requests().is_empty());

    sweep(&bench, cx).await;
    assert_eq!(bench.engine.requests().len(), 1);
    assert_eq!(sha_of(&bench, 0), tip);
    assert_eq!(bench.record(TRIGGER).last_tip, Some(tip));
}

// A claim that dies is also left and read back whole by a record written before tips existed.
#[test]
fn a_record_written_before_tips_reads_with_no_tip() {
    let record: TriggerRecord = toml::from_str("last_slot = \"2026-03-01T00:00:00Z\"\n").unwrap();
    assert_eq!(record.last_tip, None);
    let body = toml::to_string(&record).unwrap();
    assert!(!body.contains("last_tip"));
}

// Invariant: retained marker. The mark is the last tip fired for; a branch the remote no longer
// has leaves it as it is, and a new tip after that fires once.
#[gpui::test]
async fn the_mark_is_kept_when_the_branch_is_gone(cx: &mut TestAppContext) {
    let mut origin = Origin::new();
    origin.push_commit();
    let bench = bench_over(&origin, cx);
    sweep(&bench, cx).await;
    let fired = origin.push_commit();
    sweep(&bench, cx).await;
    end_runs(&bench);
    assert_eq!(bench.engine.requests().len(), 1);

    origin.delete_branch();
    let record = bench.record(TRIGGER);
    sweep(&bench, cx).await;
    sweep(&bench, cx).await;
    assert_eq!(bench.record(TRIGGER), record);
    assert_eq!(record.last_tip, Some(fired));
    assert_eq!(bench.engine.requests().len(), 1);

    let again = origin.push_commit();
    sweep(&bench, cx).await;
    assert_eq!(bench.engine.requests().len(), 2);
    assert_eq!(sha_of(&bench, 1), again);
}

// Invariant: concurrent callers. The remote mark is a swap: two engines that sweep one tip at the
// same time fire it once, and the mark holds the tip.
#[gpui::test]
async fn two_engines_sweeping_one_tip_fire_it_once(cx: &mut TestAppContext) {
    let mut origin = Origin::new();
    origin.push_commit();
    let desk = bench_over(&origin, cx);
    let laptop = Bench::new("p", &pusher(), cx);
    laptop
        .host
        .push_remotes
        .borrow_mut()
        .insert("app".to_string(), origin.remote());
    let remote = Arc::new(FakeRemote::default());
    desk.triggers.set_remote_marks(marks(&remote, "desk"));
    laptop.triggers.set_remote_marks(marks(&remote, "laptop"));

    // The first tip is recorded on the remote once, and each engine learns it.
    sweep(&desk, cx).await;
    sweep(&laptop, cx).await;
    assert_eq!(
        mark_of(&remote).tip,
        Some(origin.git(&origin.work(), &["rev-parse", "HEAD"]))
    );
    assert_eq!(mark_of(&remote).sequence, 1);
    assert!(desk.record(TRIGGER).last_tip.is_some());
    assert!(laptop.record(TRIGGER).last_tip.is_some());
    assert!(desk.engine.requests().is_empty() && laptop.engine.requests().is_empty());

    let tip = origin.push_commit();
    let at_desk = cx.update(|cx| desk.triggers.sweep_pushes(cx));
    let at_laptop = cx.update(|cx| laptop.triggers.sweep_pushes(cx));
    at_desk.await;
    at_laptop.await;
    cx.run_until_parked();

    let fired = desk.engine.requests().len() + laptop.engine.requests().len();
    assert_eq!(fired, 1, "one engine's swap won");
    let mark = mark_of(&remote);
    assert_eq!(mark.tip, Some(tip.clone()));
    assert_eq!(mark.pending, None, "the winner settled its claim");
    assert_eq!(
        mark.sequence, 3,
        "the swap that claimed and the one that settled"
    );
    let winner = if desk.engine.requests().is_empty() {
        &laptop
    } else {
        &desk
    };
    assert_eq!(sha_of(winner, 0), tip);
    assert_eq!(winner.record(TRIGGER).last_tip, Some(tip.clone()));

    for _ in 0..2 {
        sweep(&desk, cx).await;
        sweep(&laptop, cx).await;
    }
    assert_eq!(
        desk.engine.requests().len() + laptop.engine.requests().len(),
        1
    );
    assert_eq!(mark_of(&remote).sequence, 3);
}

// Invariant: crash between two writes, on the remote. An engine that swapped a tip and died before
// its claim leaves its claim pending: while it may still be settling nothing fires elsewhere, and
// once this engine has seen the dead engine's ledger ref unchanged for the lock expiry it takes
// the claim over and fires the tip once. The tip is not lost.
#[gpui::test]
async fn a_crash_between_the_mark_and_the_claim_does_not_lose_the_tip(cx: &mut TestAppContext) {
    let mut origin = Origin::new();
    let first = origin.push_commit();
    let bench = bench_over(&origin, cx);
    let remote = Arc::new(FakeRemote::default());
    let clock = Clock::new();
    bench
        .triggers
        .set_remote_marks(marks_at(&remote, "laptop", &clock));
    sweep(&bench, cx).await;

    let tip = origin.push_commit();
    let dead = marks(&remote, "desk");
    let outcome = futures::executor::block_on(dead.mark_tip(TRIGGER, &tip)).unwrap();
    assert!(matches!(outcome, TipOutcome::Won { .. }), "{outcome:?}");
    drop(dead);
    let pending = mark_of(&remote).pending.expect("the claim is pending");
    assert_eq!(pending.engine, engine("desk"));

    sweep(&bench, cx).await;
    clock.advance(DEFAULT_LOCK_EXPIRY_SECONDS - 1);
    sweep(&bench, cx).await;
    assert!(bench.engine.requests().is_empty());
    assert_eq!(bench.record(TRIGGER).last_tip, Some(first));

    clock.advance(1);
    sweep(&bench, cx).await;
    assert_eq!(bench.engine.requests().len(), 1);
    assert_eq!(sha_of(&bench, 0), tip);
    let mark = mark_of(&remote);
    assert_eq!(mark.tip, Some(tip));
    assert_eq!(mark.engine, engine("laptop"));
    assert_eq!(mark.pending, None);
    sweep(&bench, cx).await;
    sweep(&bench, cx).await;
    assert_eq!(bench.engine.requests().len(), 1, "the tip fires once");
}

// An engine that swapped a tip and stopped before its claim takes its own pending claim over at its
// next sweep, without waiting for the lock expiry.
#[gpui::test]
async fn an_engine_takes_over_its_own_claim_left_by_a_crash(cx: &mut TestAppContext) {
    let mut origin = Origin::new();
    origin.push_commit();
    let bench = bench_over(&origin, cx);
    let remote = Arc::new(FakeRemote::default());
    bench.triggers.set_remote_marks(marks(&remote, "laptop"));
    sweep(&bench, cx).await;

    let tip = origin.push_commit();
    let earlier = marks(&remote, "laptop");
    let outcome = futures::executor::block_on(earlier.mark_tip(TRIGGER, &tip)).unwrap();
    assert!(matches!(outcome, TipOutcome::Won { .. }), "{outcome:?}");
    drop(earlier);

    sweep(&bench, cx).await;
    assert_eq!(bench.engine.requests().len(), 1);
    assert_eq!(sha_of(&bench, 0), tip);
    assert_eq!(mark_of(&remote).pending, None);
    sweep(&bench, cx).await;
    assert_eq!(bench.engine.requests().len(), 1);
}

// Invariant: a skipped claim is final, on the remote as it is locally. An engine whose claim is
// skipped (its last run still active) deals with the tip: the mark keeps it, settled, so no engine
// fires it later, whichever sweeps next and whether or not the run has ended.
#[gpui::test]
async fn a_skipped_claim_keeps_the_tip_on_the_remote(cx: &mut TestAppContext) {
    let mut origin = Origin::new();
    origin.push_commit();
    let desk = bench_over(&origin, cx);
    let laptop = Bench::new("p", &pusher(), cx);
    laptop
        .host
        .push_remotes
        .borrow_mut()
        .insert("app".to_string(), origin.remote());
    let remote = Arc::new(FakeRemote::default());
    desk.triggers.set_remote_marks(marks(&remote, "desk"));
    laptop.triggers.set_remote_marks(marks(&remote, "laptop"));
    sweep(&desk, cx).await;
    sweep(&laptop, cx).await;

    origin.push_commit();
    sweep(&desk, cx).await;
    assert_eq!(desk.engine.requests().len(), 1);

    let next = origin.push_commit();
    sweep(&desk, cx).await;
    assert_eq!(desk.engine.requests().len(), 1, "the run is still active");
    assert!(matches!(
        desk.record(TRIGGER).last_result,
        Some(crate::FiringResult::Skipped { .. })
    ));
    assert_eq!(desk.record(TRIGGER).last_tip, Some(next.clone()));
    let mark = mark_of(&remote);
    assert_eq!(mark.tip, Some(next.clone()), "the tip stays dealt with");
    assert_eq!(mark.pending, None);

    sweep(&laptop, cx).await;
    assert!(
        laptop.engine.requests().is_empty(),
        "no engine fires it later"
    );
    assert_eq!(mark_of(&remote).tip, Some(next));

    end_runs(&desk);
    sweep(&desk, cx).await;
    sweep(&laptop, cx).await;
    assert_eq!(desk.engine.requests().len(), 1);
    assert!(laptop.engine.requests().is_empty());
}

// Invariant: crash between two writes, handed back. A claim whose run never started is handed back
// at the next writer start, on the remote too: the mark holds the tip before it again, so the next
// sweep fires the tip.
#[gpui::test]
async fn a_handed_back_claim_gives_the_tip_back_on_the_remote(cx: &mut TestAppContext) {
    let mut origin = Origin::new();
    let first = origin.push_commit();
    let bench = bench_over(&origin, cx);
    let remote = Arc::new(FakeRemote::default());
    let marks = marks(&remote, "desk");
    bench.triggers.set_remote_marks(marks.clone());
    sweep(&bench, cx).await;
    let tip = origin.push_commit();

    // A sweep's steps, with the start dropped as a writer that died would leave it.
    let outcome = futures::executor::block_on(marks.mark_tip(TRIGGER, &tip)).unwrap();
    assert!(matches!(outcome, TipOutcome::Won { .. }), "{outcome:?}");
    let with = FireWith {
        tip: Some(tip.clone()),
        ..FireWith::default()
    };
    cx.update(|cx| {
        let key = format!("push {tip}");
        let outcome = bench
            .triggers
            .fire_with(TRIGGER, Firing::Event { key }, with, cx);
        assert!(
            matches!(outcome, FireOutcome::Claimed { .. }),
            "{outcome:?}"
        );
        drop(bench.triggers.starts().take_all());
    });
    cx.run_until_parked();
    assert!(futures::executor::block_on(marks.settle_tip(TRIGGER, &tip)).unwrap());
    assert_eq!(mark_of(&remote).tip, Some(tip.clone()));

    let settled = cx.update(|cx| bench.triggers.settle_markers(cx));
    assert_eq!(settled.handed_back, vec![TRIGGER.to_string()]);
    cx.run_until_parked();
    let mark = mark_of(&remote);
    assert_eq!(mark.tip, Some(first));
    assert_eq!(mark.pending, None);
    assert!(bench.engine.requests().is_empty());

    sweep(&bench, cx).await;
    assert_eq!(bench.engine.requests().len(), 1);
    assert_eq!(sha_of(&bench, 0), tip);
    assert_eq!(mark_of(&remote).tip, Some(tip));
}

// Invariant: a handed-back claim whose give-back did not reach the remote is given back by this
// engine's next sweep: the mark holds the tip, this engine moved it there, and its own record holds
// neither the tip nor a firing of it. That sweep only gives the tip back; the one after fires it.
#[gpui::test]
async fn a_give_back_that_failed_is_retried_by_the_next_sweep(cx: &mut TestAppContext) {
    let mut origin = Origin::new();
    let first = origin.push_commit();
    let bench = bench_over(&origin, cx);
    let remote = Arc::new(FakeRemote::default());
    let marks = marks(&remote, "desk");
    bench.triggers.set_remote_marks(marks.clone());
    sweep(&bench, cx).await;
    let tip = origin.push_commit();

    let outcome = futures::executor::block_on(marks.mark_tip(TRIGGER, &tip)).unwrap();
    assert!(matches!(outcome, TipOutcome::Won { .. }), "{outcome:?}");
    let with = FireWith {
        tip: Some(tip.clone()),
        ..FireWith::default()
    };
    cx.update(|cx| {
        let key = format!("push {tip}");
        let outcome = bench
            .triggers
            .fire_with(TRIGGER, Firing::Event { key }, with, cx);
        assert!(
            matches!(outcome, FireOutcome::Claimed { .. }),
            "{outcome:?}"
        );
        drop(bench.triggers.starts().take_all());
    });
    cx.run_until_parked();
    assert!(futures::executor::block_on(marks.settle_tip(TRIGGER, &tip)).unwrap());

    // The claim is handed back here while the remote cannot be reached: its give-back fails.
    remote.set_unreachable(true);
    let settled = cx.update(|cx| bench.triggers.settle_markers(cx));
    assert_eq!(settled.handed_back, vec![TRIGGER.to_string()]);
    cx.run_until_parked();
    remote.set_unreachable(false);
    assert_eq!(
        mark_of(&remote).tip,
        Some(tip.clone()),
        "the give-back failed"
    );
    assert_eq!(bench.record(TRIGGER).last_tip, Some(first.clone()));

    sweep(&bench, cx).await;
    assert!(
        bench.engine.requests().is_empty(),
        "this sweep gives back only"
    );
    let mark = mark_of(&remote);
    assert_eq!(mark.tip, Some(first));
    assert_eq!(mark.pending, None);

    sweep(&bench, cx).await;
    assert_eq!(bench.engine.requests().len(), 1);
    assert_eq!(sha_of(&bench, 0), tip);
    assert_eq!(mark_of(&remote).tip, Some(tip));
    sweep(&bench, cx).await;
    assert_eq!(bench.engine.requests().len(), 1, "the tip fires once");
}

// `keep_host_alive` counts a push trigger as a swept trigger while `github_lanes.enabled` is on,
// so a project with only push triggers keeps its host up; with the setting off it does not.
#[gpui::test]
async fn a_push_trigger_counts_as_swept_only_while_the_setting_is_on(cx: &mut TestAppContext) {
    enable(false, cx);
    let bench = Bench::new("p", &pusher(), cx);
    assert!(!cx.update(|cx| bench.triggers.has_timer(cx)));
    enable(true, cx);
    assert!(cx.update(|cx| bench.triggers.has_timer(cx)));
    let timer = Bench::new("q", &file(&[crate::triggers_tests::nightly("")]), cx);
    enable(false, cx);
    assert!(cx.update(|cx| timer.triggers.has_timer(cx)));
}

// The stored inputs of a `trigger fire` command may set only the inputs the trigger declares: any
// other name is refused before the claim, so nothing is recorded or started.
#[gpui::test]
async fn stored_inputs_the_trigger_does_not_declare_are_refused(cx: &mut TestAppContext) {
    let origin = Origin::new();
    let bench = bench_over(&origin, cx);
    let fire = |inputs: &[(&str, &str)]| crate::TriggersCommand::Fire {
        name: TRIGGER.to_string(),
        scheduled: false,
        person: None,
        inputs: Some(
            inputs
                .iter()
                .map(|(name, text)| (name.to_string(), text.to_string()))
                .collect(),
        ),
    };
    let refused = cx.update(|cx| {
        crate::host_commands::trigger_reply(
            &bench.triggers,
            fire(&[("sha", "abc"), ("token", "x")]),
            false,
            cx,
        )
    });
    let error = format!("{:#}", refused.unwrap_err());
    assert!(error.contains("token"), "{error}");
    assert!(error.contains("it declares sha"), "{error}");
    assert_eq!(bench.record(TRIGGER), TriggerRecord::default());

    cx.update(|cx| {
        crate::host_commands::trigger_reply(&bench.triggers, fire(&[("sha", "abc")]), false, cx)
    })
    .unwrap();
    cx.run_until_parked();
    assert_eq!(bench.engine.requests().len(), 1);
    assert_eq!(sha_of(&bench, 0), "abc");
}

// A mark written for a timer (no tip in its body) reads as a mark with no tip: the first tip is
// recorded without firing, and what the record held stays.
#[gpui::test]
async fn a_mark_written_before_tips_existed_holds_no_tip(_cx: &mut TestAppContext) {
    let remote = Arc::new(FakeRemote::default());
    let desk = marks(&remote, "desk");
    futures::executor::block_on(desk.mark(TRIGGER, base() + hours(3))).unwrap();
    let body = remote.body(&trigger_key(TRIGGER).unwrap()).unwrap();
    assert!(!body.contains("tip"), "{body}");
    let before = mark_of(&remote);
    assert_eq!(before.tip, None);

    let outcome = futures::executor::block_on(desk.mark_tip(TRIGGER, "abc")).unwrap();
    assert_eq!(outcome, TipOutcome::Recorded);
    let after = mark_of(&remote);
    assert_eq!(after.tip.as_deref(), Some("abc"));
    assert_eq!(after.last_slot, before.last_slot);
    assert_eq!(after.sequence, 2);
    // A timer's mark after it keeps the tip.
    futures::executor::block_on(desk.mark(TRIGGER, base() + hours(30))).unwrap();
    assert_eq!(mark_of(&remote).tip.as_deref(), Some("abc"));
    let outcome = futures::executor::block_on(desk.mark_tip(TRIGGER, "abc")).unwrap();
    assert!(matches!(outcome, TipOutcome::Unchanged { .. }));
}

#[gpui::test]
async fn ls_remote_answers_the_exact_branch_and_hides_the_token(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let mut origin = Origin::new();
    let tip = origin.push_commit();
    let remote = origin.remote();
    assert_eq!(ls_remote_tip(&remote, "main").await.unwrap(), Some(tip));
    assert_eq!(ls_remote_tip(&remote, "other").await.unwrap(), None);

    // A branch whose name ends in the pattern is not the branch asked for.
    origin.git(
        &origin.work(),
        &[
            "push",
            "--quiet",
            "origin",
            "HEAD:refs/heads/a/refs/heads/side",
        ],
    );
    assert_eq!(ls_remote_tip(&remote, "side").await.unwrap(), None);

    // A failure names git's complaint with the token blanked, never its value.
    let secret = "tok-91c2e7-secret-value";
    let failing = PushRemote {
        url: origin
            .base
            .join(format!("{secret}.git"))
            .display()
            .to_string(),
        token: Some(PushToken {
            variable: "HOSTED_REPO_TOKEN".to_string(),
            value: secret.into(),
        }),
        ..origin.remote()
    };
    let error = format!("{:#}", ls_remote_tip(&failing, "main").await.unwrap_err());
    assert!(error.contains("ls-remote failed"), "{error}");
    assert!(!error.contains(secret), "{error}");
    assert!(error.contains("<redacted>"), "{error}");
    let shown = PushRemote {
        token: failing.token.clone(),
        ..origin.remote()
    };
    assert!(!format!("{shown:?}").contains(secret));

    // A name that is not a token's is refused by the command, not run.
    let refused = PushRemote {
        token: Some(PushToken {
            variable: "LD_PRELOAD".to_string(),
            value: "x".into(),
        }),
        ..origin.remote()
    };
    assert!(ls_remote_tip(&refused, "main").await.is_err());
}

// The claim of a firing that the trigger declares through `push.sha` and no tip is refused.
#[gpui::test]
async fn a_manual_firing_of_a_push_trigger_has_no_sha(cx: &mut TestAppContext) {
    let origin = Origin::new();
    let bench = bench_over(&origin, cx);
    let outcome = bench.fire(
        TRIGGER,
        Firing::Manual {
            by: "kim".to_string(),
        },
        cx,
    );
    assert!(matches!(outcome, FireOutcome::Claimed { .. }));
    let record = bench.record(TRIGGER);
    assert_eq!(record.last_tip, None);
    assert!(
        matches!(&record.last_result, Some(crate::FiringResult::Failed { why }) if why.contains("push.sha")),
        "{:?}",
        record.last_result
    );
    assert!(bench.engine.requests().is_empty());
}

// A hosted firing's stored inputs are the texts the workflow starts with, in place of the
// declaration's sources: a firing job reads no `push.sha`, the pass resolved it.
#[gpui::test]
async fn a_firing_with_stored_inputs_starts_the_workflow_with_them(cx: &mut TestAppContext) {
    let origin = Origin::new();
    let bench = bench_over(&origin, cx);
    let tip = "0123456789abcdef0123456789abcdef01234567".to_string();
    let with = FireWith {
        inputs: Some(std::collections::BTreeMap::from([(
            "sha".to_string(),
            tip.clone(),
        )])),
        ..FireWith::default()
    };
    let outcome = cx.update(|cx| {
        bench.triggers.fire_with(
            TRIGGER,
            Firing::Manual {
                by: "kim".to_string(),
            },
            with,
            cx,
        )
    });
    cx.run_until_parked();
    assert!(
        matches!(outcome, FireOutcome::Claimed { .. }),
        "{outcome:?}"
    );
    assert_eq!(bench.engine.requests().len(), 1);
    assert_eq!(sha_of(&bench, 0), tip);
}

// The `trigger fire` command carries the stored inputs, and a command without them still parses.
#[test]
fn the_fire_command_carries_stored_inputs_when_it_has_them() {
    let with: crate::TriggersCommand = serde_json::from_value(serde_json::json!({
        "verb": "fire", "name": "t", "inputs": { "sha": "abc" },
    }))
    .unwrap();
    assert!(matches!(
        with,
        crate::TriggersCommand::Fire { inputs: Some(inputs), .. } if inputs["sha"] == "abc"
    ));
    let without: crate::TriggersCommand =
        serde_json::from_value(serde_json::json!({ "verb": "fire", "name": "t" })).unwrap();
    assert!(matches!(
        without,
        crate::TriggersCommand::Fire { inputs: None, .. }
    ));
    let null: crate::TriggersCommand =
        serde_json::from_value(serde_json::json!({ "verb": "fire", "name": "t", "inputs": null }))
            .unwrap();
    assert!(matches!(
        null,
        crate::TriggersCommand::Fire { inputs: None, .. }
    ));
}

// Invariant: an engine that is not a hosted runner of the trigger's lane kind never sweeps, marks
// or fires a workflow push trigger; the hosted dispatcher owns it. The runner of the kind fires it.
#[gpui::test]
async fn a_desktop_engine_leaves_a_hosted_kind_push_trigger_to_the_dispatcher(
    cx: &mut TestAppContext,
) {
    let mut origin = Origin::new();
    origin.push_commit();
    let bench = bench_over(&origin, cx);
    let remote = Arc::new(FakeRemote::default());
    bench.triggers.set_remote_marks(marks(&remote, "desk"));
    bench
        .triggers
        .set_hosted_trigger_runner(Some("gh".to_string()));
    cx.update(|cx| {
        bongos_lanes::EngineScope {
            runner: None,
            only_kind: None,
        }
        .set(cx)
    });

    sweep(&bench, cx).await;
    origin.push_commit();
    sweep(&bench, cx).await;

    assert_eq!(bench.host.push_asked.get(), 0);
    assert_eq!(bench.record(TRIGGER), TriggerRecord::default());
    assert_eq!(remote.body(&trigger_key(TRIGGER).unwrap()), None);
    assert!(bench.engine.requests().is_empty());

    // The runner of the kind sweeps it: the first sweep records the tip, the next fires.
    cx.update(|cx| {
        bongos_lanes::EngineScope {
            runner: Some("gh".to_string()),
            only_kind: None,
        }
        .set(cx)
    });
    sweep(&bench, cx).await;
    let tip = origin.push_commit();
    sweep(&bench, cx).await;
    assert_eq!(bench.engine.requests().len(), 1);
    assert_eq!(sha_of(&bench, 0), tip);
}

// A kind that is not hosted (no runner label resolved) keeps firing on a desktop engine.
#[gpui::test]
async fn a_local_kind_push_trigger_still_fires_on_a_desktop_engine(cx: &mut TestAppContext) {
    let mut origin = Origin::new();
    origin.push_commit();
    let bench = bench_over(&origin, cx);
    bench.triggers.set_hosted_trigger_runner(None);
    cx.update(|cx| {
        bongos_lanes::EngineScope {
            runner: None,
            only_kind: None,
        }
        .set(cx)
    });
    sweep(&bench, cx).await;
    let tip = origin.push_commit();
    sweep(&bench, cx).await;
    assert_eq!(bench.engine.requests().len(), 1);
    assert_eq!(sha_of(&bench, 0), tip);
}
